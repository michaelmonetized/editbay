#!/usr/bin/env bash
# Local CI verification suite for EditBay (michaelmonetized/editbay).
# Headless, OOM-safe (5.7 GB RAM / zram), R2 fail-closed (zero GitHub Actions).
#
# Recommended invocation (handles /tmp/fleet-ci-heavy.lock, RAM/swap guard,
# cgroup v2 MemoryHigh=2560M / MemoryMax=3200M ceiling, and logging; pass
# --build-timeout 1800 [or 2400 on cold/temp-clone runs]):
#   FLEET_CI_STRICT=1 ~/Projects/fleet-ci/run-ci.sh --no-pull --build-timeout 1800 ~/Projects/editbay
#
# Standalone invocation should serialize heavy Rust builds externally (do NOT
# self-lock inside this script, or run-ci.sh would deadlock):
#   flock -o -w 600 /tmp/fleet-ci-heavy.lock nice -n 10 bash scripts/ci-local.sh
set -euo pipefail

unset CDPATH BASH_ENV ENV \
  DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS \
  HYPRLAND_INSTANCE_SIGNATURE SWAYSOCK

# Dynamically scrub ambient GIT_*, GITLEAKS_*, PYTHON*, and EDITBAY_* overrides
# so builds, tests, and secret scans never inherit stale host state.
for _ci_var in "${!GIT_@}" "${!GITLEAKS_@}" "${!PYTHON@}" "${!EDITBAY_@}"; do
  unset "$_ci_var"
done
unset _ci_var

export PYTHONDONTWRITEBYTECODE=1

usage() {
  cat <<'USAGE'
Usage: scripts/ci-local.sh [options]

Run EditBay's headless, OOM-safe, R2 fail-closed local CI verification suite:
  0. Fail-fast gitleaks override & pinned evidence preflight
  1. Shell syntax checks (bash -n) on scripts/*.sh and bin/*
  2. cargo fmt --all -- --check
  3. cargo clippy --locked --all-targets (-- -D warnings by default / under --strict)
  4. Unified default-members cargo test (3-step OOM-safe build/link/run;
     external CPU-lavapipe receipt tests are #[ignore]; run manually under the
     receipt harness with `-- --ignored --skip hevc_main10`)
  5. cargo build --locked (12 default workspace crates)
  6. Offline R2 CI regression suite (scripts/test-ci-local.sh)
  7. Post-build gitleaks override/pin check + O_NOFOLLOW secret scan (HEAD, staged, working tree / non-git)

Options:
  --strict           Enforce strict mode (forbids --skip-gitleaks / FLEET_CI_SKIP_GITLEAKS=1
                     and forces `-D warnings` on cargo clippy)
  --skip-gitleaks    Skip gitleaks policy checks and secret scan (forbidden under
                     --strict / FLEET_CI_STRICT=1 / FLEET_CI_REQUIRE_GITLEAKS=1)
  --frozen           Pass --frozen (--locked --offline) to Cargo
  -h, --help         Show this help and exit

Environment overrides (pass through fleet-ci/run-ci.sh):
  FLEET_CI_REPO_DIR              Override target repository root (non-symlink)
  FLEET_CI_STRICT=1              Equivalent to --strict (0|1)
  FLEET_CI_SKIP_GITLEAKS=1       Equivalent to --skip-gitleaks (0|1; forbidden in strict mode)
  FLEET_CI_REQUIRE_GITLEAKS=1    Forbid skipping gitleaks even outside --strict (0|1)
  FLEET_CI_CLIPPY_DENY_WARNINGS  Pass `-D warnings` to clippy (0|1; default: 1; forced 1 under --strict)
  FLEET_CI_CARGO_OFFLINE=1       Equivalent to --frozen (0|1)
  FLEET_CI_TEMP_CLONE=1          Disable Cargo incremental compilation on disposable clones (0|1)
  CARGO_BUILD_JOBS               Parallel Cargo jobs (default: 2 if >=2560MB avail, else 1;
                                 capped to 1 on heavy test-link & build stages unless set)
  RUST_TEST_THREADS              Parallel test threads (default: 2)
  RAYON_NUM_THREADS              Rayon worker threads (default: 2)
  TOKIO_WORKER_THREADS           Tokio worker threads (default: 2)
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

warn() {
  printf 'WARN [ci-local]: %s\n' "$*" >&2
}

parse_bool_env() {
  local name="$1" raw="${2:-}" default_val="$3" out_var="$4"
  case "$raw" in
    "") printf -v "$out_var" '%s' "$default_val" ;;
    0) printf -v "$out_var" '%s' "0" ;;
    1) printf -v "$out_var" '%s' "1" ;;
    *) die "$name must be 0 or 1 (got '$raw')" ;;
  esac
}

require_pos_int() {
  local name="$1" val="$2"
  [[ "$val" =~ ^[1-9][0-9]*$ ]] || die "$name must be a positive integer (got '$val')"
}

bootstrap_path() {
  local new_path="" entry home_clean="${HOME:-}"
  while [[ "$home_clean" != "/" && "$home_clean" == */ ]]; do
    home_clean="${home_clean%/}"
  done
  local -a preferred=()
  if [[ -n "$home_clean" && "$home_clean" == /* && "$home_clean" != "/" && ! -L "$home_clean" && -d "$home_clean" ]]; then
    preferred=(
      "$home_clean/.local/bin"
      "$home_clean/.vite-plus/bin"
      "$home_clean/.bun/bin"
      "$home_clean/.cargo/bin"
      "$home_clean/.local/share/pnpm"
      "$home_clean/.local/share/mise/shims"
    )
  fi
  if (( ${#preferred[@]} > 0 )); then
    for entry in "${preferred[@]}"; do
      if [[ -d "$entry" ]]; then
        case ":${new_path}:" in
          *":$entry:"*) ;;
          *) new_path="${new_path:+$new_path:}$entry" ;;
        esac
      fi
    done
  fi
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

# Parse CLI args before validating ambient env vars so --help always exits 0.
CLI_STRICT=0
CLI_SKIP_GITLEAKS=0
CLI_FROZEN=0
while (( $# > 0 )); do
  case "$1" in
    --strict) CLI_STRICT=1; shift ;;
    --skip-gitleaks) CLI_SKIP_GITLEAKS=1; shift ;;
    --frozen) CLI_FROZEN=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die_usage "Unknown option: $1 (use --help for usage)" ;;
  esac
done

env_strict=0
env_skip_gitleaks=0
env_require_gitleaks=0
env_cargo_offline=0
env_temp_clone=0
env_clippy_deny_warnings=1

parse_bool_env "FLEET_CI_STRICT" "${FLEET_CI_STRICT:-}" 0 env_strict
parse_bool_env "FLEET_CI_SKIP_GITLEAKS" "${FLEET_CI_SKIP_GITLEAKS:-}" 0 env_skip_gitleaks
parse_bool_env "FLEET_CI_REQUIRE_GITLEAKS" "${FLEET_CI_REQUIRE_GITLEAKS:-}" 0 env_require_gitleaks
parse_bool_env "FLEET_CI_CARGO_OFFLINE" "${FLEET_CI_CARGO_OFFLINE:-}" 0 env_cargo_offline
parse_bool_env "FLEET_CI_TEMP_CLONE" "${FLEET_CI_TEMP_CLONE:-}" 0 env_temp_clone
parse_bool_env "FLEET_CI_CLIPPY_DENY_WARNINGS" "${FLEET_CI_CLIPPY_DENY_WARNINGS:-}" 1 env_clippy_deny_warnings

STRICT=0
SKIP_GITLEAKS=0
REQUIRE_GITLEAKS=0
CARGO_OFFLINE=0
CLIPPY_DENY_WARNINGS="$env_clippy_deny_warnings"

if (( CLI_STRICT == 1 || env_strict == 1 )); then STRICT=1; fi
if (( CLI_SKIP_GITLEAKS == 1 || env_skip_gitleaks == 1 )); then SKIP_GITLEAKS=1; fi
if (( STRICT == 1 || env_require_gitleaks == 1 )); then REQUIRE_GITLEAKS=1; fi
if (( CLI_FROZEN == 1 || env_cargo_offline == 1 )); then CARGO_OFFLINE=1; fi
if (( STRICT == 1 )); then CLIPPY_DENY_WARNINGS=1; fi

if (( SKIP_GITLEAKS == 1 && (STRICT == 1 || REQUIRE_GITLEAKS == 1) )); then
  die "Refusing --skip-gitleaks / FLEET_CI_SKIP_GITLEAKS=1 when strict mode (--strict / FLEET_CI_STRICT=1) or FLEET_CI_REQUIRE_GITLEAKS=1 is active"
fi

# Validate integer resource overrides early before creating temporary directories.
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

if (( env_temp_clone == 1 )) && [[ -z "${CARGO_INCREMENTAL:-}" ]]; then
  export CARGO_INCREMENTAL=0
fi

# Unified cleanup traps initialized before creating any temporary directories.
CI_TMPDIR=""
CI_WORK=""
CLEANUP_DONE=0
safe_rm_dir() {
  local d="$1"
  if [[ -n "$d" && "$d" == /* && "$d" != "/" && ! -L "$d" && -d "$d" ]]; then
    find "$d" -type d ! -perm -u+rwx -exec chmod u+rwx -- {} \; 2>/dev/null || true
    rm -rf -- "$d"
  fi
}
cleanup() {
  local rc=$?
  if (( CLEANUP_DONE == 1 )); then
    return "$rc"
  fi
  CLEANUP_DONE=1
  set +e
  safe_rm_dir "${CI_WORK:-}"
  safe_rm_dir "${CI_TMPDIR:-}"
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

bootstrap_path

command -v python3 >/dev/null 2>&1 || die "Required tool not found on PATH: python3"
PYTHON3_BIN="$(command -v python3)"
if [[ "$PYTHON3_BIN" == */mise/shims/* ]] && [[ -x /usr/bin/python3 ]]; then
  PYTHON3_BIN="/usr/bin/python3"
fi

# Validate directory paths via Python (trailing-slash, newline, writability, and ancestor-symlink safe).
validate_dir_py() {
  local mode="$1" raw="$2" label="$3"
  "$PYTHON3_BIN" -I -B - "$mode" "$raw" "$label" <<'PY'
import os
import stat
import sys

mode, raw, label = sys.argv[1], sys.argv[2], sys.argv[3]
if not raw:
    sys.stderr.write(f"ERROR [ci-local]: {label} is empty\n")
    sys.exit(1)
if "\n" in raw or "\r" in raw:
    sys.stderr.write(f"ERROR [ci-local]: refusing newline in {label}\n")
    sys.exit(1)

trimmed = raw.rstrip("/") or "/"
if trimmed == "/":
    sys.stderr.write(f"ERROR [ci-local]: refusing root directory as {label}\n")
    sys.exit(1)

if mode == "tmpdir":
    if not os.path.isabs(trimmed):
        sys.stderr.write(f"ERROR [ci-local]: {label} must be an absolute path: {raw}\n")
        sys.exit(1)
    parts = [p for p in trimmed.split("/") if p]
    if ".." in parts:
        sys.stderr.write(f"ERROR [ci-local]: refusing '..' component in {label}: {raw}\n")
        sys.exit(1)
    cur = ""
    st = None
    for part in parts:
        cur = f"{cur}/{part}"
        try:
            st = os.lstat(cur)
        except OSError as exc:
            sys.stderr.write(f"ERROR [ci-local]: {label} path inaccessible ({cur}): {exc}\n")
            sys.exit(1)
        if stat.S_ISLNK(st.st_mode):
            sys.stderr.write(f"ERROR [ci-local]: refusing symlinked {label} or symlink component: {raw} ({cur})\n")
            sys.exit(1)
    if st is None or not stat.S_ISDIR(st.st_mode):
        sys.stderr.write(f"ERROR [ci-local]: {label} is not a directory: {raw}\n")
        sys.exit(1)
    canon = os.path.realpath(trimmed, strict=True)
    norm = os.path.normpath(trimmed)
    if "\n" in canon or "\r" in canon:
        sys.stderr.write(f"ERROR [ci-local]: refusing newline in canonical {label}\n")
        sys.exit(1)
    if canon != norm or canon == "/":
        sys.stderr.write(f"ERROR [ci-local]: refusing {label} resolving through symlink or root: {raw} -> {canon}\n")
        sys.exit(1)
    if not os.access(canon, os.R_OK | os.W_OK | os.X_OK):
        sys.stderr.write(f"ERROR [ci-local]: {label} is not readable/writable/searchable: {raw}\n")
        sys.exit(1)
    sys.stdout.write(canon)
elif mode in ("absdir", "dir"):
    if mode == "absdir":
        if not os.path.isabs(trimmed):
            sys.stderr.write(f"ERROR [ci-local]: {label} must be an absolute path: {raw}\n")
            sys.exit(1)
        if ".." in [p for p in trimmed.split("/") if p]:
            sys.stderr.write(f"ERROR [ci-local]: refusing '..' component in {label}: {raw}\n")
            sys.exit(1)
    try:
        st = os.lstat(trimmed)
    except OSError as exc:
        sys.stderr.write(f"ERROR [ci-local]: {label} does not exist: {raw} ({exc})\n")
        sys.exit(1)
    if stat.S_ISLNK(st.st_mode):
        sys.stderr.write(f"ERROR [ci-local]: refusing symlink {label}: {raw}\n")
        sys.exit(1)
    if not stat.S_ISDIR(st.st_mode):
        sys.stderr.write(f"ERROR [ci-local]: {label} is not a directory: {raw}\n")
        sys.exit(1)
    canon = os.path.realpath(trimmed, strict=True)
    if "\n" in canon or "\r" in canon or canon == "/":
        sys.stderr.write(f"ERROR [ci-local]: refusing invalid canonical {label}\n")
        sys.exit(1)
    sys.stdout.write(canon)
else:
    sys.stderr.write(f"ERROR [ci-local]: unknown validation mode: {mode}\n")
    sys.exit(1)
PY
}

# Validate core directories + recursion guard + optional caller TMPDIR in one Python invocation.
validate_startup_paths_py() {
  "$PYTHON3_BIN" -I -B - "$@" <<'PY'
import os
import stat
import sys

raw_home, raw_script_parent, raw_fleet_repo, raw_active_repo, raw_tmpdir = sys.argv[1:6]


def die(msg):
    sys.stderr.write(f"ERROR [ci-local]: {msg}\n")
    sys.exit(1)


def check_dir(mode, raw, label):
    if not raw:
        die(f"{label} is empty")
    if "\n" in raw or "\r" in raw:
        die(f"refusing newline in {label}")
    trimmed = raw.rstrip("/") or "/"
    if trimmed == "/":
        die(f"refusing root directory as {label}")

    if mode == "tmpdir":
        if not os.path.isabs(trimmed):
            die(f"{label} must be an absolute path: {raw}")
        parts = [p for p in trimmed.split("/") if p]
        if ".." in parts:
            die(f"refusing '..' component in {label}: {raw}")
        cur = ""
        st = None
        for part in parts:
            cur = f"{cur}/{part}"
            try:
                st = os.lstat(cur)
            except OSError as exc:
                die(f"{label} path inaccessible ({cur}): {exc}")
            if stat.S_ISLNK(st.st_mode):
                die(f"refusing symlinked {label} or symlink component: {raw} ({cur})")
        if st is None or not stat.S_ISDIR(st.st_mode):
            die(f"{label} is not a directory: {raw}")
        canon = os.path.realpath(trimmed, strict=True)
        norm = os.path.normpath(trimmed)
        if "\n" in canon or "\r" in canon:
            die(f"refusing newline in canonical {label}")
        if canon != norm or canon == "/":
            die(f"refusing {label} resolving through symlink or root: {raw} -> {canon}")
        if not os.access(canon, os.R_OK | os.W_OK | os.X_OK):
            die(f"{label} is not readable/writable/searchable: {raw}")
        return canon

    if mode == "absdir":
        if not os.path.isabs(trimmed):
            die(f"{label} must be an absolute path: {raw}")
        if ".." in [p for p in trimmed.split("/") if p]:
            die(f"refusing '..' component in {label}: {raw}")
    try:
        st = os.lstat(trimmed)
    except OSError as exc:
        die(f"{label} does not exist: {raw} ({exc})")
    if stat.S_ISLNK(st.st_mode):
        die(f"refusing symlink {label}: {raw}")
    if not stat.S_ISDIR(st.st_mode):
        die(f"{label} is not a directory: {raw}")
    canon = os.path.realpath(trimmed, strict=True)
    if "\n" in canon or "\r" in canon or canon == "/":
        die(f"refusing invalid canonical {label}")
    return canon


canon_home = check_dir("absdir", raw_home, "HOME")
script_dir = check_dir("dir", raw_script_parent, "script directory")
script_repo_dir = check_dir("dir", f"{script_dir}/..", "script repository directory")
repo_dir = check_dir("dir", raw_fleet_repo, "FLEET_CI_REPO_DIR") if raw_fleet_repo else script_repo_dir

if raw_active_repo and raw_active_repo == repo_dir:
    die(f"Refusing nested recursive invocation on {repo_dir}")

tmp_canon = ""
if raw_tmpdir:
    tmp_canon = check_dir("tmpdir", raw_tmpdir, "TMPDIR")
    if tmp_canon == repo_dir or tmp_canon.startswith(repo_dir + "/"):
        die(f"Refusing TMPDIR inside repository directory: {tmp_canon} (repo: {repo_dir})")

sys.stdout.write(f"{canon_home}\n{script_dir}\n{script_repo_dir}\n{repo_dir}\n{tmp_canon or '-'}\n")
PY
}

SCRIPT_SOURCE="${BASH_SOURCE[0]}"
[[ -f "$SCRIPT_SOURCE" && ! -L "$SCRIPT_SOURCE" ]] || die "Refusing missing or symlinked script path: $SCRIPT_SOURCE"
SCRIPT_PARENT="$(dirname -- "$SCRIPT_SOURCE")"

_startup_paths="$(validate_startup_paths_py \
  "${HOME:-}" \
  "$SCRIPT_PARENT" \
  "${FLEET_CI_REPO_DIR:-}" \
  "${_EDITBAY_CI_ACTIVE_REPO:-}" \
  "${TMPDIR:-}")"
{
  IFS= read -r CANON_HOME
  IFS= read -r SCRIPT_DIR
  IFS= read -r SCRIPT_REPO_DIR
  IFS= read -r REPO_DIR
  IFS= read -r tmp_canon
} <<< "$_startup_paths"
unset _startup_paths
if [[ "$tmp_canon" == "-" ]]; then
  tmp_canon=""
fi

export _EDITBAY_CI_ACTIVE_REPO="$REPO_DIR"

# Disk-backed TMPDIR strictly inside canonical $HOME (avoid RAM-backed /tmp tmpfs
# and satisfy EditBay Rust tests asserting temp paths start under /home).
# Fail closed on any invalid, symlinked, ancestor-symlinked, relative, '..', '/',
# unwritable, or in-repo TMPDIR. Never delete caller's adopted TMPDIR.
use_caller_tmp=0
if [[ -n "$tmp_canon" ]]; then
  tmp_fs="$(LC_ALL=C stat -f -c '%T' -- "$tmp_canon" 2>/dev/null || true)"
  if [[ "$tmp_canon" == "$CANON_HOME/"* && -n "$tmp_fs" && "$tmp_fs" != "tmpfs" && "$tmp_fs" != "ramfs" ]]; then
    export TMPDIR="$tmp_canon"
    use_caller_tmp=1
  fi
fi
if (( use_caller_tmp == 0 )); then
  cache_dir="$CANON_HOME/.cache"
  if [[ "$cache_dir" == "$REPO_DIR" || "$cache_dir" == "$REPO_DIR/"* ]]; then
    die "Refusing cache directory inside repository directory: $cache_dir"
  fi
  [[ ! -L "$cache_dir" ]] || die "Refusing symlinked cache directory: $cache_dir"
  if [[ -e "$cache_dir" && ! -d "$cache_dir" ]]; then
    die "Cache path exists and is not a directory: $cache_dir"
  fi
  mkdir -p -- "$cache_dir"
  cache_canon="$(validate_dir_py tmpdir "$cache_dir" "cache directory")"
  if [[ "$cache_canon" == "$REPO_DIR" || "$cache_canon" == "$REPO_DIR/"* ]]; then
    die "Refusing cache directory inside repository directory: $cache_canon"
  fi
  old_umask="$(umask)"
  umask 077
  CI_TMPDIR="$(mktemp -d -- "$cache_canon/editbay-ci.XXXXXX")"
  umask "$old_umask"
  [[ -d "$CI_TMPDIR" && ! -L "$CI_TMPDIR" ]] || die "Failed to create private temporary directory"
  export TMPDIR="$CI_TMPDIR"
fi
if [[ "$TMPDIR" == "$REPO_DIR" || "$TMPDIR" == "$REPO_DIR/"* ]]; then
  die "Refusing TMPDIR inside repository directory: $TMPDIR (repo: $REPO_DIR)"
fi
export TMP="$TMPDIR"
export TEMP="$TMPDIR"

old_umask="$(umask)"
umask 077
CI_WORK="$(mktemp -d -- "$TMPDIR/editbay-work.XXXXXX")"
mkdir -p -m 700 -- \
  "$CI_WORK/tmp" \
  "$CI_WORK/wt-scan" \
  "$CI_WORK/xdg/cache" \
  "$CI_WORK/xdg/state" \
  "$CI_WORK/xdg/config" \
  "$CI_WORK/xdg/data" \
  "$CI_WORK/xdg/runtime"
EMPTY_IGNORE="$CI_WORK/empty.gitleaksignore"
PINNED_IGNORE="$CI_WORK/pinned.gitleaksignore"
: > "$EMPTY_IGNORE"
chmod 600 -- "$EMPTY_IGNORE"
umask "$old_umask"

# Isolate XDG state/cache/runtime so CI never touches ~/.cache/editbay,
# ~/.local/state/editbay, or live /run/user/$UID sockets.
export XDG_CACHE_HOME="$CI_WORK/xdg/cache"
export XDG_STATE_HOME="$CI_WORK/xdg/state"
export XDG_CONFIG_HOME="$CI_WORK/xdg/config"
export XDG_DATA_HOME="$CI_WORK/xdg/data"
export XDG_RUNTIME_DIR="$CI_WORK/xdg/runtime"

cd -- "$REPO_DIR"
[[ -f Cargo.toml && ! -L Cargo.toml ]] || die "Cargo.toml missing or symlink in $REPO_DIR"
[[ -d scripts && ! -L scripts ]] || die "scripts directory missing or symlink in $REPO_DIR"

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

IN_GIT_REPO=0
detect_git_repo() {
  IN_GIT_REPO=0
  if [[ -e "$REPO_DIR/.git" || -L "$REPO_DIR/.git" ]]; then
    [[ ! -L "$REPO_DIR/.git" ]] || die "Refusing symlinked .git in repository root: $REPO_DIR/.git"
    [[ -d "$REPO_DIR/.git" || -f "$REPO_DIR/.git" ]] || die "Refusing non-regular/non-directory .git in repository root: $REPO_DIR/.git"
    command -v git >/dev/null 2>&1 || die "Repository contains .git but git is not found on PATH"
    local git_top canon_top
    git_top="$(git rev-parse --show-toplevel)" || die "Failed to inspect git repository at $REPO_DIR"
    canon_top="$(validate_dir_py dir "$git_top" "git toplevel")"
    [[ "$canon_top" == "$REPO_DIR" ]] || die "git toplevel ($canon_top) does not match repository root ($REPO_DIR)"
    IN_GIT_REPO=1
  fi
}

# Fail-closed gitleaks override/pin policy:
# Never walks target/ or artifacts/. Rejects all .gitleaks.toml files (working tree & git index),
# rejects any nested .gitleaksignore (working tree & git index), strictly pins root .gitleaksignore
# (working tree AND staged git index) to the 6 pre-existing r2-temporal SHA-256 digest false
# positives via dir_fd O_NOFOLLOW reads, copies the validated bytes into $PINNED_IGNORE (0600)
# to close TOCTOU, and pins both evidence files' SHA-256 and git index/history blob OIDs.
check_gitleaks_policy() {
  if [[ -e .gitleaks.toml || -L .gitleaks.toml ]]; then
    die "Refusing forbidden .gitleaks.toml override file in repository root"
  fi

  local git_state_file="$CI_WORK/in-git-repo.state"
  "$PYTHON3_BIN" -I -B - "$REPO_DIR" "$PINNED_IGNORE" "$git_state_file" <<'PY'
import hashlib
import os
import shutil
import stat
import subprocess
import sys

if not (hasattr(os, "O_NOFOLLOW") and hasattr(os, "O_DIRECTORY") and hasattr(os, "O_NONBLOCK")):
    sys.stderr.write("ERROR [ci-local]: os.O_NOFOLLOW/O_DIRECTORY/O_NONBLOCK are required for policy verification\n")
    sys.exit(1)

repo_dir, pinned_out, git_state_out = sys.argv[1:4]
repo_prefix = repo_dir + os.sep
dir_flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0)
leaf_flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | getattr(os, "O_CLOEXEC", 0)
dst_flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0)

expected_ignores = [
    "docs/evidence/r2-temporal/camera.json:generic-api-key:8",
    "docs/evidence/r2-temporal/camera.json:generic-api-key:19",
    "docs/evidence/r2-temporal/camera.json:generic-api-key:61",
    "docs/evidence/r2-temporal/camera.json:generic-api-key:72",
    "docs/evidence/r2-temporal/recording.json:generic-api-key:8",
    "docs/evidence/r2-temporal/recording.json:generic-api-key:19",
]

pinned_sha256 = {
    "docs/evidence/r2-temporal/camera.json": "f0e2ce4ed27219b917bb62dfa25962eb10412cc16d786c57a14b968bd6c9ea4c",
    "docs/evidence/r2-temporal/recording.json": "15b629e3aa51b595f4b177e8bf9cd21c5ddc11ebd338f145469e3b93cedf415c",
}
pinned_oids = {
    "docs/evidence/r2-temporal/camera.json": "5800c5cae3d4a2b4ba1acfa43025b867459f01bf",
    "docs/evidence/r2-temporal/recording.json": "bd53febb6cfd4fbcb8fc3744cead04df6ca9b868",
}
zero_oid = "0" * 40

# Single-pass working-tree walk (replaces two separate `find .` walks over all files).
bad_toml = []
nested_ignore = []


def scan_overrides(cur_path, is_root):
    with os.scandir(cur_path) as it:
        for entry in it:
            name = entry.name
            if name == ".gitleaks.toml":
                bad_toml.append(entry.path)
            elif name == ".gitleaksignore" and not is_root:
                nested_ignore.append(entry.path)
            try:
                is_dir = entry.is_dir(follow_symlinks=False)
            except OSError:
                is_dir = False
            if is_dir:
                if name == ".git" or (is_root and name in ("target", "artifacts")):
                    continue
                scan_overrides(entry.path, False)


scan_overrides(".", True)
if bad_toml:
    sys.stderr.write("ERROR [ci-local]: Refusing forbidden .gitleaks.toml override file(s):\n")
    for p in bad_toml:
        sys.stderr.write(f"{p}\n")
    sys.exit(1)
if nested_ignore:
    sys.stderr.write("ERROR [ci-local]: Refusing unexpected nested .gitleaksignore file(s):\n")
    for p in nested_ignore:
        sys.stderr.write(f"{p}\n")
    sys.exit(1)


def read_regular_nofollow(root_fd, rel):
    parts = rel.split("/")
    cur_fd = root_fd
    leaf_fd = -1
    try:
        for comp in parts[:-1]:
            try:
                next_fd = os.open(comp, dir_flags, dir_fd=cur_fd)
            except OSError as exc:
                sys.stderr.write(
                    f"ERROR [ci-local]: refusing missing or symlinked ancestor directory '{comp}' for {rel}: {exc}\n"
                )
                sys.exit(1)
            if cur_fd != root_fd:
                os.close(cur_fd)
            cur_fd = next_fd

        try:
            leaf_fd = os.open(parts[-1], leaf_flags, dir_fd=cur_fd)
        except OSError as exc:
            sys.stderr.write(f"ERROR [ci-local]: pinned file missing or symlink: {rel} ({exc})\n")
            sys.exit(1)

        st_fd = os.fstat(leaf_fd)
        if not stat.S_ISREG(st_fd.st_mode):
            sys.stderr.write(f"ERROR [ci-local]: pinned file is not regular: {rel}\n")
            sys.exit(1)

        full = os.path.join(repo_dir, *parts)
        canon = os.path.realpath(full, strict=True)
        st_canon = os.lstat(canon)
        if canon != os.path.normpath(full) or not canon.startswith(repo_prefix):
            sys.stderr.write(f"ERROR [ci-local]: pinned file resolves outside repo or via symlink: {rel} -> {canon}\n")
            sys.exit(1)
        if (st_fd.st_dev, st_fd.st_ino) != (st_canon.st_dev, st_canon.st_ino):
            sys.stderr.write(f"ERROR [ci-local]: pinned file inode changed during verification: {rel}\n")
            sys.exit(1)

        with os.fdopen(leaf_fd, "rb", closefd=True) as f:
            leaf_fd = -1
            return f.read()
    finally:
        if leaf_fd >= 0:
            os.close(leaf_fd)
        if cur_fd != root_fd:
            os.close(cur_fd)


def validate_ignore_bytes(raw, label):
    if b"\r" in raw:
        sys.stderr.write(f"ERROR [ci-local]: Refusing CR byte in {label}\n")
        sys.exit(1)
    entries = []
    for line in raw.decode("utf-8").splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        entries.append(stripped)
    if len(entries) != len(set(entries)) or set(entries) != set(expected_ignores):
        sys.stderr.write(
            f"ERROR [ci-local]: Unexpected {label} entries.\nExpected: {expected_ignores}\nActual:   {entries}\n"
        )
        sys.exit(1)


root_fd = os.open(repo_dir, dir_flags)
try:
    ignore_raw = read_regular_nofollow(root_fd, ".gitleaksignore")
    validate_ignore_bytes(ignore_raw, ".gitleaksignore")

    for rel, expected_digest in pinned_sha256.items():
        data = read_regular_nofollow(root_fd, rel)
        actual_digest = hashlib.sha256(data).hexdigest()
        if actual_digest != expected_digest:
            sys.stderr.write(
                f"ERROR [ci-local]: Pinned evidence file digest mismatch for {rel}: got {actual_digest}, expected {expected_digest}\n"
            )
            sys.exit(1)
finally:
    os.close(root_fd)

# Atomically replace $PINNED_IGNORE inside $CI_WORK with mode 0600 (O_CREAT|O_EXCL|O_NOFOLLOW).
try:
    os.unlink(pinned_out)
except FileNotFoundError:
    pass
out_fd = os.open(pinned_out, dst_flags, 0o600)
try:
    with os.fdopen(out_fd, "wb", closefd=True) as out_f:
        out_fd = -1
        out_f.write(ignore_raw)
finally:
    if out_fd >= 0:
        os.close(out_fd)

# Detect git repository and verify git index + HEAD history pins in the same Python process.
in_git_repo = 0
git_entry = os.path.join(repo_dir, ".git")
try:
    st_git = os.lstat(git_entry)
    has_git_entry = True
except FileNotFoundError:
    st_git = None
    has_git_entry = False

if has_git_entry:
    if stat.S_ISLNK(st_git.st_mode):
        sys.stderr.write(f"ERROR [ci-local]: Refusing symlinked .git in repository root: {git_entry}\n")
        sys.exit(1)
    if not (stat.S_ISDIR(st_git.st_mode) or stat.S_ISREG(st_git.st_mode)):
        sys.stderr.write(f"ERROR [ci-local]: Refusing non-regular/non-directory .git in repository root: {git_entry}\n")
        sys.exit(1)
    if shutil.which("git") is None:
        sys.stderr.write("ERROR [ci-local]: Repository contains .git but git is not found on PATH\n")
        sys.exit(1)
    top_proc = subprocess.run(["git", "rev-parse", "--show-toplevel"], capture_output=True, text=True)
    if top_proc.returncode != 0:
        sys.stderr.write(f"ERROR [ci-local]: Failed to inspect git repository at {repo_dir}\n")
        sys.exit(1)
    git_top = top_proc.stdout.rstrip("\n")
    if "\n" in git_top or "\r" in git_top or not git_top:
        sys.stderr.write("ERROR [ci-local]: refusing invalid canonical git toplevel\n")
        sys.exit(1)
    st_top = os.lstat(git_top.rstrip("/") or "/")
    if stat.S_ISLNK(st_top.st_mode) or not stat.S_ISDIR(st_top.st_mode):
        sys.stderr.write(f"ERROR [ci-local]: invalid git toplevel: {git_top}\n")
        sys.exit(1)
    canon_top = os.path.realpath(git_top, strict=True)
    if canon_top != repo_dir:
        sys.stderr.write(f"ERROR [ci-local]: git toplevel ({canon_top}) does not match repository root ({repo_dir})\n")
        sys.exit(1)
    in_git_repo = 1

    # 1) Reject any tracked .gitleaks.toml anywhere or any nested tracked .gitleaksignore (even under target/artifacts).
    all_proc = subprocess.run(["git", "ls-files", "-z"], capture_output=True, check=True)
    bad_tracked = []
    for raw in all_proc.stdout.split(b"\0"):
        if not raw:
            continue
        rel = raw.decode("utf-8", errors="replace")
        parts = rel.split("/")
        if ".gitleaks.toml" in parts:
            bad_tracked.append(rel)
        elif ".gitleaksignore" in parts and rel != ".gitleaksignore":
            bad_tracked.append(rel)
    if bad_tracked:
        sys.stderr.write("ERROR [ci-local]: Unexpected tracked gitleaks override file in git index:\n")
        for item in bad_tracked:
            sys.stderr.write(f"  {item}\n")
        sys.exit(1)

    # 2) Verify staged/index root .gitleaksignore is a single stage-0 regular file matching the exact 6-entry policy.
    ign_ls = subprocess.run(["git", "ls-files", "-s", "-z", "--", ".gitleaksignore"], capture_output=True, check=True)
    ign_entries = [e for e in ign_ls.stdout.split(b"\0") if e]
    if len(ign_entries) != 1:
        sys.stderr.write(f"ERROR [ci-local]: Expected single stage-0 .gitleaksignore in git index (found {len(ign_entries)})\n")
        sys.exit(1)
    meta_b, path_b = ign_entries[0].split(b"\t", 1)
    mode, _oid, stage = meta_b.decode("ascii").split()
    if path_b != b".gitleaksignore" or stage != "0" or mode != "100644":
        sys.stderr.write(f"ERROR [ci-local]: Invalid git index entry for .gitleaksignore: mode={mode} stage={stage}\n")
        sys.exit(1)

    staged_ign = subprocess.run(["git", "cat-file", "-p", ":.gitleaksignore"], capture_output=True, check=True).stdout
    if b"\r" in staged_ign:
        sys.stderr.write("ERROR [ci-local]: Refusing CR byte in staged .gitleaksignore\n")
        sys.exit(1)
    staged_lines = []
    for line in staged_ign.decode("utf-8").splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        staged_lines.append(stripped)
    if len(staged_lines) != len(set(staged_lines)) or set(staged_lines) != set(expected_ignores):
        sys.stderr.write(
            f"ERROR [ci-local]: Unexpected staged .gitleaksignore entries.\nExpected: {expected_ignores}\nActual:   {staged_lines}\n"
        )
        sys.exit(1)

    # 3) Verify pinned evidence files in git index and full HEAD history.
    paths = list(pinned_oids.keys())
    ls_out = subprocess.run(["git", "ls-files", "-s", "-z", "--", *paths], capture_output=True, check=True).stdout
    seen = {}
    for raw in ls_out.split(b"\0"):
        if not raw:
            continue
        meta_b, path_b = raw.split(b"\t", 1)
        path = path_b.decode("utf-8", errors="replace")
        mode, oid, stage = meta_b.decode("ascii").split()
        if stage != "0" or mode != "100644":
            sys.stderr.write(f"ERROR [ci-local]: Unexpected index mode/stage ({mode}/{stage}) for pinned file {path}\n")
            sys.exit(1)
        if path in seen:
            sys.stderr.write(f"ERROR [ci-local]: Duplicate index entry for pinned file {path}\n")
            sys.exit(1)
        if oid != pinned_oids.get(path):
            sys.stderr.write(
                f"ERROR [ci-local]: Staged/index blob OID mismatch for {path}: got {oid}, expected {pinned_oids.get(path)}\n"
            )
            sys.exit(1)
        seen[path] = oid
    if set(seen.keys()) != set(pinned_oids.keys()):
        sys.stderr.write(f"ERROR [ci-local]: Missing pinned file(s) in git index: {sorted(set(pinned_oids) - set(seen))}\n")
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
                sys.stderr.write(f"ERROR [ci-local]: Unexpected git log --raw path entry: {path!r}\n")
                sys.exit(1)
            fields = meta.lstrip(":").split()
            old_oid, new_oid = fields[2], fields[3]
            allowed = {zero_oid, pinned_oids[path]}
            if old_oid not in allowed or new_oid not in allowed:
                sys.stderr.write(
                    f"ERROR [ci-local]: Unpinned git history blob OID for {path}: old={old_oid} new={new_oid} (expected in {sorted(allowed)})\n"
                )
                sys.exit(1)

with open(git_state_out, "w", encoding="ascii") as sf:
    sf.write(f"{in_git_repo}\n")
PY
  IFS= read -r IN_GIT_REPO < "$git_state_file"

  printf 'Gitleaks policy verified: zero .gitleaks.toml, exact 6-entry .gitleaksignore, pinned evidence files intact.\n'
}

# Stage working-tree or non-git files into $CI_WORK/wt-scan using strict dual-dir_fd
# + O_NOFOLLOW traversal on BOTH source and destination, rejecting '..' traversal,
# absolute paths, symlink escapes, non-regular files, and inode swaps.
# Skips ONLY exact root .gitleaksignore (after verifying S_ISREG via dir_fd lstat).
copy_for_scan_batch() {
  local mode="$1"
  local tracked_list="$2"
  local untracked_list="$3"
  "$PYTHON3_BIN" -I -B - "$mode" "$REPO_DIR" "$CI_WORK/wt-scan" "$tracked_list" "$untracked_list" <<'PY'
import os
import shutil
import stat
import sys

if not (hasattr(os, "O_NOFOLLOW") and hasattr(os, "O_DIRECTORY") and hasattr(os, "O_NONBLOCK")):
    sys.stderr.write("ERROR [ci-local]: os.O_NOFOLLOW/O_DIRECTORY/O_NONBLOCK are required for safe secret-scan staging\n")
    sys.exit(1)

mode, repo_dir, scan_dir, tracked_path, untracked_path = sys.argv[1:6]
repo_prefix = repo_dir + os.sep

heavy_top_dirs = {"target", "artifacts"}
heavy_nested_dirs = {".git"}


def read_nul_paths(path):
    if not path:
        return []
    with open(path, "rb") as f:
        raw = f.read()
    out = []
    for item in raw.split(b"\0"):
        if not item:
            continue
        rel = os.fsdecode(item)
        if rel.startswith("./"):
            rel = rel[2:]
        if not rel:
            sys.stderr.write("ERROR [ci-local]: refusing empty relative path during secret scan\n")
            sys.exit(1)
        out.append(rel)
    return out


def is_heavy_untracked(parts):
    if len(parts) > 1 and parts[0] in heavy_top_dirs:
        return True
    return any(p in heavy_nested_dirs for p in parts[:-1])


dir_flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0)
leaf_flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | getattr(os, "O_CLOEXEC", 0)
dst_flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0)


def stage_one(root_fd, scan_root_fd, rel):
    if not rel or rel.startswith("/") or rel == ".":
        sys.stderr.write(f"ERROR [ci-local]: refusing unsafe relative path during secret scan: {rel}\n")
        sys.exit(1)
    parts = rel.split("/")
    if any(p in ("", ".", "..") for p in parts):
        sys.stderr.write(f"ERROR [ci-local]: refusing unsafe path component during secret scan: {rel}\n")
        sys.exit(1)
    if ".gitleaks.toml" in parts:
        sys.stderr.write(f"ERROR [ci-local]: refusing .gitleaks.toml override file during secret scan: {rel}\n")
        sys.exit(1)
    if parts == [".gitleaksignore"]:
        try:
            st_ign = os.lstat(".gitleaksignore", dir_fd=root_fd)
        except OSError as exc:
            sys.stderr.write(f"ERROR [ci-local]: failed to stat root .gitleaksignore during secret scan: {exc}\n")
            sys.exit(1)
        if not stat.S_ISREG(st_ign.st_mode):
            sys.stderr.write("ERROR [ci-local]: refusing symlink or non-regular root .gitleaksignore during secret scan\n")
            sys.exit(1)
        return False
    if ".gitleaksignore" in parts:
        sys.stderr.write(f"ERROR [ci-local]: refusing nested .gitleaksignore override file during secret scan: {rel}\n")
        sys.exit(1)

    cur_fd = root_fd
    dst_cur_fd = scan_root_fd
    leaf_fd = -1
    dst_fd = -1
    try:
        for comp in parts[:-1]:
            try:
                next_fd = os.open(comp, dir_flags, dir_fd=cur_fd)
            except OSError as exc:
                sys.stderr.write(
                    f"ERROR [ci-local]: refusing unsafe or symlinked directory component '{comp}' in {rel}: {exc}\n"
                )
                sys.exit(1)
            if cur_fd != root_fd:
                os.close(cur_fd)
            cur_fd = next_fd

        try:
            leaf_fd = os.open(parts[-1], leaf_flags, dir_fd=cur_fd)
        except OSError as exc:
            sys.stderr.write(
                f"ERROR [ci-local]: refusing symlink or unreadable file during secret scan: {rel} ({exc})\n"
            )
            sys.exit(1)

        st_fd = os.fstat(leaf_fd)
        if not stat.S_ISREG(st_fd.st_mode):
            sys.stderr.write(f"ERROR [ci-local]: refusing non-regular file during secret scan: {rel}\n")
            sys.exit(1)

        full = os.path.join(repo_dir, *parts)
        try:
            canon = os.path.realpath(full, strict=True)
            st_canon = os.lstat(canon)
        except OSError as exc:
            sys.stderr.write(
                f"ERROR [ci-local]: failed to canonicalize file during secret scan: {rel} ({exc})\n"
            )
            sys.exit(1)
        if canon != os.path.normpath(full) or not canon.startswith(repo_prefix):
            sys.stderr.write(
                f"ERROR [ci-local]: refusing file resolving outside repo or via symlink: {rel} -> {canon}\n"
            )
            sys.exit(1)
        if (st_fd.st_dev, st_fd.st_ino) != (st_canon.st_dev, st_canon.st_ino):
            sys.stderr.write(
                f"ERROR [ci-local]: refusing file whose inode changed during secret scan: {rel}\n"
            )
            sys.exit(1)

        for comp in parts[:-1]:
            try:
                os.mkdir(comp, 0o700, dir_fd=dst_cur_fd)
            except FileExistsError:
                pass
            next_dst_fd = os.open(comp, dir_flags, dir_fd=dst_cur_fd)
            if dst_cur_fd != scan_root_fd:
                os.close(dst_cur_fd)
            dst_cur_fd = next_dst_fd

        dst_fd = os.open(parts[-1], dst_flags, 0o600, dir_fd=dst_cur_fd)
        with os.fdopen(leaf_fd, "rb", closefd=True) as src:
            leaf_fd = -1
            with os.fdopen(dst_fd, "wb", closefd=True) as dst:
                dst_fd = -1
                shutil.copyfileobj(src, dst, length=1024 * 1024)
        return True
    finally:
        if dst_fd >= 0:
            os.close(dst_fd)
        if leaf_fd >= 0:
            os.close(leaf_fd)
        if dst_cur_fd != scan_root_fd:
            os.close(dst_cur_fd)
        if cur_fd != root_fd:
            os.close(cur_fd)


root_fd = os.open(repo_dir, dir_flags)
scan_root_fd = os.open(scan_dir, dir_flags)
try:
    seen = set()
    copied = 0

    for rel in read_nul_paths(tracked_path):
        if rel in seen:
            continue
        seen.add(rel)
        parts = rel.split("/")
        if ".git" in parts[:-1]:
            continue
        if stage_one(root_fd, scan_root_fd, rel):
            copied += 1

    for rel in read_nul_paths(untracked_path):
        if rel in seen:
            continue
        seen.add(rel)
        parts = rel.split("/")
        if is_heavy_untracked(parts):
            continue
        if stage_one(root_fd, scan_root_fd, rel):
            copied += 1
    if mode == "git":
        def walk_special(cur_path, rel_prefix, is_root):
            added = 0
            with os.scandir(cur_path) as it:
                for entry in it:
                    name = entry.name
                    rel = f"{rel_prefix}/{name}" if rel_prefix else name
                    try:
                        st_e = entry.stat(follow_symlinks=False)
                    except OSError:
                        st_e = None
                    if st_e is not None and stat.S_ISDIR(st_e.st_mode):
                        if name == ".git" or (is_root and name in heavy_top_dirs):
                            continue
                        added += walk_special(entry.path, rel, False)
                    elif st_e is None or not (stat.S_ISREG(st_e.st_mode) or stat.S_ISLNK(st_e.st_mode)):
                        if rel not in seen:
                            seen.add(rel)
                            if stage_one(root_fd, scan_root_fd, rel):
                                added += 1
            return added

        copied += walk_special(repo_dir, "", True)
    else:
        def walk_nongit(cur_path, rel_prefix, is_root):
            added = 0
            with os.scandir(cur_path) as it:
                for entry in it:
                    name = entry.name
                    rel = f"{rel_prefix}/{name}" if rel_prefix else name
                    try:
                        st_e = entry.stat(follow_symlinks=False)
                    except OSError:
                        st_e = None
                    if st_e is not None and stat.S_ISDIR(st_e.st_mode):
                        if name == ".git" or (is_root and name in heavy_top_dirs):
                            continue
                        added += walk_nongit(entry.path, rel, False)
                    else:
                        if rel not in seen:
                            seen.add(rel)
                            if stage_one(root_fd, scan_root_fd, rel):
                                added += 1
            return added

        copied += walk_nongit(repo_dir, "", True)
finally:
    os.close(scan_root_fd)
    os.close(root_fd)

sys.stdout.write(str(copied))
PY
}

run_gitleaks_git() {
  local ignore_path="$1"
  shift
  env -u GITLEAKS_CONFIG -u GITLEAKS_CONFIG_TOML \
    TMPDIR="$CI_WORK/tmp" TMP="$CI_WORK/tmp" TEMP="$CI_WORK/tmp" \
    gitleaks git --no-banner --no-color --redact --ignore-gitleaks-allow \
    --gitleaks-ignore-path "$ignore_path" "$@"
}

run_gitleaks_dir() {
  local ignore_path="$1"
  shift
  env -u GITLEAKS_CONFIG -u GITLEAKS_CONFIG_TOML \
    TMPDIR="$CI_WORK/tmp" TMP="$CI_WORK/tmp" TEMP="$CI_WORK/tmp" \
    gitleaks dir --max-archive-depth 2 --no-banner --no-color --redact \
    --ignore-gitleaks-allow --gitleaks-ignore-path "$ignore_path" "$@"
}

run_gitleaks_scan() {
  safe_rm_dir "$CI_WORK/wt-scan"
  mkdir -p -m 700 -- "$CI_WORK/wt-scan"

  local scans_run=0
  local copied=0
  if (( IN_GIT_REPO == 1 )); then
    local staged_rc=0
    git diff --cached --quiet -- || staged_rc=$?
    if (( staged_rc == 1 )); then
      printf 'Scanning staged changes with gitleaks...\n'
      run_gitleaks_git "$PINNED_IGNORE" --staged
      scans_run=$((scans_run + 1))
    elif (( staged_rc > 1 )); then
      die "git diff --cached --quiet failed with exit code $staged_rc"
    fi

    if git rev-parse --verify HEAD >/dev/null 2>&1; then
      printf 'Scanning HEAD commit history with gitleaks...\n'
      run_gitleaks_git "$PINNED_IGNORE" --log-opts="HEAD"
      scans_run=$((scans_run + 1))
    fi

    local wt_tracked="$CI_WORK/wt-tracked.nul"
    local wt_untracked="$CI_WORK/wt-untracked.nul"
    git diff --no-renames -z --name-only --diff-filter=d > "$wt_tracked"
    git ls-files -z --others --exclude-standard > "$wt_untracked"

    copied="$(copy_for_scan_batch git "$wt_tracked" "$wt_untracked")"
    if (( copied > 0 )); then
      printf 'Scanning %d unstaged/untracked working-tree file(s) with gitleaks dir...\n' "$copied"
      run_gitleaks_dir "$EMPTY_IGNORE" -- "$CI_WORK/wt-scan"
      scans_run=$((scans_run + 1))
    fi

    (( scans_run > 0 )) || die "No commits, staged changes, or working-tree files were scanned by gitleaks in $REPO_DIR"
  else
    copied="$(copy_for_scan_batch nongit "" "")"
    (( copied > 0 )) || die "No files found to scan in non-git directory $REPO_DIR"
    printf 'Scanning %d non-git file(s) with gitleaks dir...\n' "$copied"
    (
      cd -- "$CI_WORK/wt-scan"
      run_gitleaks_dir "$PINNED_IGNORE" -- .
    )
  fi
}

# Stage 0: Fail-fast gitleaks policy preflight BEFORE build-tool checks and heavy Cargo stages.
if (( SKIP_GITLEAKS == 0 )); then
  run_stage "gitleaks override & evidence pin preflight" check_gitleaks_policy
  command -v gitleaks >/dev/null 2>&1 \
    || die "gitleaks is required on PATH (pass --skip-gitleaks or FLEET_CI_SKIP_GITLEAKS=1 outside strict mode to bypass)"
else
  warn "Skipping gitleaks secret scan (--skip-gitleaks / FLEET_CI_SKIP_GITLEAKS=1)"
fi

# Fail-fast required native build/test tools (git & gitleaks checked conditionally above).
for tool in bash sh cargo cc pkg-config ffmpeg ffprobe sha256sum; do
  command -v "$tool" >/dev/null 2>&1 || die "Required tool not found on PATH: $tool"
done
cargo fmt --version >/dev/null 2>&1 || die "rustfmt component not available (cargo fmt --version failed)"
cargo clippy --version >/dev/null 2>&1 || die "clippy component not available (cargo clippy --version failed)"

declare -a cargo_lock_args=(--locked)
if (( CARGO_OFFLINE == 1 )); then
  cargo_lock_args=(--frozen)
fi

declare -a clippy_tail=()
if (( CLIPPY_DENY_WARNINGS == 1 )); then
  clippy_tail=(-- -D warnings)
fi

printf '[ci-local] repo=%s cargo=%s jobs=%s test_threads=%s lock=%s strict=%d gitleaks=%d tmpdir=%s mem_avail=%sMB swap_free=%sMB\n' \
  "$REPO_DIR" "$(cargo --version)" "$CARGO_BUILD_JOBS" "$RUST_TEST_THREADS" \
  "${cargo_lock_args[*]}" "$STRICT" "$((1 - SKIP_GITLEAKS))" "$TMPDIR" \
  "$(mem_field_mb MemAvailable)" "$(mem_field_mb SwapFree)"

# Stage 1: Shell syntax checks on required and discovered repo scripts and launchers
check_shell_syntax() {
  local -a required_sh=(
    scripts/ci-local.sh
    scripts/test-ci-local.sh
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
run_stage "cargo clippy (${cargo_lock_args[*]} --all-targets ${clippy_tail[*]:-})" \
  cargo clippy ${cargo_lock_args[@]+"${cargo_lock_args[@]}"} --all-targets ${clippy_tail[@]+"${clippy_tail[@]}"}

# Stage 4: Unified default-members test build/link/run (avoids per-package Cargo
# feature-unification duplication while keeping heavy binary linking strictly 1-at-a-time
# inside fleet-ci MemoryMax=3200M).
# Note: External CPU-lavapipe receipt tests in editbay-delivery and editbay-app are
# #[ignore]; run manually under the receipt harness with `-- --ignored --skip hevc_main10`.
run_stage "cargo test compile libs (${cargo_lock_args[*]} --lib --no-run)" \
  cargo test ${cargo_lock_args[@]+"${cargo_lock_args[@]}"} --lib --no-run

run_stage "cargo test link targets (${cargo_lock_args[*]} --no-run)" \
  run_heavy_link_cmd cargo test ${cargo_lock_args[@]+"${cargo_lock_args[@]}"} --no-run

run_stage "cargo test (${cargo_lock_args[*]} -- --test-threads=$RUST_TEST_THREADS)" \
  cargo test ${cargo_lock_args[@]+"${cargo_lock_args[@]}"} -- --test-threads="$RUST_TEST_THREADS"

# Stage 5: Debug workspace build (capped to 1 job unless caller overrode)
run_stage "cargo build (${cargo_lock_args[*]})" \
  run_heavy_link_cmd cargo build ${cargo_lock_args[@]+"${cargo_lock_args[@]}"}

# Stage 6: Offline R2 CI regression suite
run_ci_local_tests() {
  [[ -f scripts/test-ci-local.sh && ! -L scripts/test-ci-local.sh ]] \
    || die "scripts/test-ci-local.sh missing or symlink"
  TMPDIR="$CI_WORK/tmp" TMP="$CI_WORK/tmp" TEMP="$CI_WORK/tmp" \
    bash -- scripts/test-ci-local.sh
}
if (( SKIP_GITLEAKS == 1 )) && ! command -v gitleaks >/dev/null 2>&1; then
  warn "Skipping scripts/test-ci-local.sh (--skip-gitleaks active and gitleaks is not on PATH)"
else
  run_stage "scripts/test-ci-local.sh" run_ci_local_tests
fi

# Stage 7: Post-build fail-closed gitleaks override/pin check + secret scan
if (( SKIP_GITLEAKS == 0 )); then
  run_stage "gitleaks override & evidence pin check" check_gitleaks_policy
  run_stage "gitleaks secret scan" run_gitleaks_scan
fi

printf '\n[ci-local] ALL STAGES PASSED (%d stages; mem_avail=%sMB swap_free=%sMB)\n' \
  "$stages_run" "$(mem_field_mb MemAvailable)" "$(mem_field_mb SwapFree)"
