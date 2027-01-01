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
# Scrub any inherited exported shell functions (BASH_FUNC_*) and hostile shell
# options BEFORE enabling strict mode or invoking builtins/binaries so callers
# cannot shadow set, unset, builtin, command, compgen, read, true, :, shopt,
# export, exec, break, env, find, bash, git, python3, cargo, or gitleaks —
# even under simultaneous shadowing, TMOUT, hostile SHELLOPTS/BASHOPTS, or
# POSIXLY_CORRECT smuggling.
POSIXLY_CORRECT=1
unset -f -- unset builtin command compgen read set true : shopt export exec break 2>/dev/null || :
set +o posix +o errexit +o nounset +o pipefail +o allexport +o noclobber +o noglob +o keyword +o xtrace +o verbose +o monitor +o errtrace +o functrace +o physical +o histexpand
builtin export -n -- SHELLOPTS BASHOPTS 2>/dev/null || builtin true
builtin unset -v -- POSIXLY_CORRECT TMOUT BASH_COMPAT PS4 GLOBIGNORE FUNCNEST EXECIGNORE _fleet_ci_fd0 _fleet_ci_fd1 _fleet_ci_fd2 _fleet_ci_fd2_closed _fleet_ci_fn _fleet_ci_env _fleet_ci_env_bin
builtin shopt -u inherit_errexit nocasematch nocaseglob nullglob failglob dotglob extglob globstar localvar_inherit localvar_unset lastpipe xpg_echo expand_aliases execfail extdebug cdable_vars assoc_expand_once array_expand_once varredir_close bash_source_fullpath compat31 compat32 compat40 compat41 compat42 compat43 compat44 2>/dev/null || builtin true
# Track whether FD 2 started closed (or Bash 5.3 opened the script file O_RDONLY
# onto a closed FD 2) so BASH_XTRACEFD restore and procsub teardown never leave
# an O_RDONLY script or pipe descriptor attached to FD 2.
_fleet_ci_fd2_closed=0
if ! { builtin true 9>&2; }; then
  _fleet_ci_fd2_closed=1
elif [[ -r /proc/self/fdinfo/2 ]]; then
  while IFS=$' \t' builtin read -r _fleet_ci_fn _fleet_ci_env _fleet_ci_env_bin; do
    if [[ "$_fleet_ci_fn" == "flags:" ]]; then
      case "$_fleet_ci_env" in
        ''|*[!0-7]*) ;;
        *) if (( (8#"$_fleet_ci_env" & 3) == 0 )); then _fleet_ci_fd2_closed=1; fi ;;
      esac
      builtin break
    fi
  done < /proc/self/fdinfo/2
  builtin unset -v -- _fleet_ci_fn _fleet_ci_env _fleet_ci_env_bin
fi
# Bash 5.3 closes the descriptor named by BASH_XTRACEFD when unset; preserve
# any open standard FDs (0/1/2) via plain `exec` (never `builtin exec`, which
# does not persist {var} redirections) and leave closed FDs closed.
if [[ -n "${BASH_XTRACEFD+x}" ]]; then
  _fleet_ci_fd0="" _fleet_ci_fd1="" _fleet_ci_fd2=""
  if { builtin true 9<&0; } 2>/dev/null; then exec {_fleet_ci_fd0}<&0; fi
  if { builtin true 9>&1; } 2>/dev/null; then exec {_fleet_ci_fd1}>&1; fi
  if (( _fleet_ci_fd2_closed == 0 )) && { builtin true 9>&2; }; then exec {_fleet_ci_fd2}>&2; fi
  builtin unset -v -- BASH_XTRACEFD
  if [[ -n "$_fleet_ci_fd0" ]]; then exec 0<&"$_fleet_ci_fd0" {_fleet_ci_fd0}<&-; fi
  if [[ -n "$_fleet_ci_fd1" ]]; then exec 1>&"$_fleet_ci_fd1" {_fleet_ci_fd1}>&-; fi
  if [[ -n "$_fleet_ci_fd2" ]]; then exec 2>&"$_fleet_ci_fd2" {_fleet_ci_fd2}>&-; fi
  builtin unset -v -- _fleet_ci_fd0 _fleet_ci_fd1 _fleet_ci_fd2
fi
while IFS= builtin read -r _fleet_ci_fn; do
  if [[ -n "$_fleet_ci_fn" ]]; then
    builtin unset -f -- "$_fleet_ci_fn"
  fi
done < <(builtin compgen -A function || builtin true)
builtin wait "$!" 2>/dev/null || builtin true
builtin unset -v -- _fleet_ci_fn
builtin export -n -- IFS 2>/dev/null || builtin true
IFS=$' \t\n'
builtin set -euo pipefail
_fleet_ci_env_bin=""
if [[ -f /usr/bin/env && -x /usr/bin/env ]]; then
  _fleet_ci_env_bin="/usr/bin/env"
elif [[ -f /bin/env && -x /bin/env ]]; then
  _fleet_ci_env_bin="/bin/env"
else
  _fleet_ci_env_bin="$(builtin type -P -- env 2>/dev/null || builtin true)"
  if [[ -z "$_fleet_ci_env_bin" || "$_fleet_ci_env_bin" != /* || ! -f "$_fleet_ci_env_bin" || ! -x "$_fleet_ci_env_bin" ]]; then
    builtin printf 'ERROR [ci-local]: required env binary not found for residual BASH_FUNC_* check\n' >&2 || builtin true
    builtin exit 1
  fi
fi
while IFS= builtin read -r -d '' _fleet_ci_env || [[ -n "$_fleet_ci_env" ]]; do
  if [[ "${_fleet_ci_env%%=*}" == BASH_FUNC_* ]]; then
    builtin printf 'ERROR [ci-local]: refusing residual BASH_FUNC_* environment variable: %s\n' "${_fleet_ci_env%%=*}" >&2 || builtin true
    builtin exit 1
  fi
done < <("$_fleet_ci_env_bin" -0)
builtin wait "$!"
if (( _fleet_ci_fd2_closed == 1 )); then
  exec 2>&-
fi
builtin unset -v -- _fleet_ci_env _fleet_ci_env_bin _fleet_ci_fn _fleet_ci_fd2_closed

builtin unset -v -- CDPATH BASH_ENV ENV GLOBIGNORE FUNCNEST EXECIGNORE BASH_COMPAT \
  TAR_OPTIONS UNZIP UNZIPOPT GZIP BZIP BZIP2 XZ_OPT XZ_DEFAULTS \
  DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS \
  HYPRLAND_INSTANCE_SIGNATURE SWAYSOCK \
  XDG_CURRENT_DESKTOP XDG_SESSION_TYPE DESKTOP_SESSION \
  TMP TEMP CI_TMPDIR CI_WORK BASE_TMPDIR CLEANUP_DONE EMPTY_IGNORE PINNED_IGNORE \
  STRICT SKIP_GITLEAKS REQUIRE_GITLEAKS CARGO_OFFLINE CLIPPY_DENY_WARNINGS \
  CLI_STRICT CLI_SKIP_GITLEAKS CLI_FROZEN USER_SET_BUILD_JOBS \
  env_strict env_skip_gitleaks env_require_gitleaks env_cargo_offline \
  env_temp_clone env_clippy_deny_warnings avail_mb old_umask tmp_fs tool \
  cargo_lock_args clippy_tail stages_run \
  SCRIPT_SOURCE INVOKED_SCRIPT SCRIPT_PARENT INVOKED_PARENT SCRIPT_DIR INVOKED_DIR SCRIPT_REPO_DIR \
  CANON_HOME REPO_DIR tmp_canon cache_canon cache_dir use_caller_tmp \
  _paths_out _paths_rest _mk_dir _mk_rc _mk_canon _py_rc IN_GIT_REPO \
  READLINK_BIN PYTHON3_BIN ENV_BIN FIND_BIN MKTEMP_BIN DIRNAME_BIN STAT_BIN stat_bin \
  BASH_BIN GIT_BIN GITLEAKS_BIN CARGO_BIN \
  _fleet_ci_fd0 _fleet_ci_fd1 _fleet_ci_fd2 _fleet_ci_fd2_closed \
  _fleet_ci_fn _fleet_ci_env _fleet_ci_env_bin \
  _editbay_ci_fd0 _editbay_ci_fd1 _editbay_ci_fd2

# Dynamically scrub ambient GIT_*, GITLEAKS_*, PYTHON*, EDITBAY_*, CLIPPY_*,
# and non-allowlisted CARGO*/RUST* overrides so builds, tests, and secret scans
# never inherit stale host state or invalidate warm target/ caches.
for _ci_var in "${!GIT_@}" "${!GITLEAKS_@}" "${!PYTHON@}" "${!EDITBAY_@}" "${!CLIPPY_@}"; do
  builtin unset -v -- "$_ci_var"
done
for _ci_var in "${!CARGO@}" "${!RUST@}"; do
  case "$_ci_var" in
    CARGO_HOME|CARGO_TARGET_DIR|CARGO_BUILD_JOBS|CARGO_INCREMENTAL|CARGO_TERM_COLOR|\
    RUSTUP_HOME|RUSTUP_TOOLCHAIN|RUST_BACKTRACE|RUST_LOG|RUST_TEST_THREADS) ;;
    *) builtin unset -v -- "$_ci_var" ;;
  esac
done
builtin unset -v -- _ci_var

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
  printf 'ERROR [ci-local]: %s\n' "$*" >&2 || true
  exit 1
}

die_usage() {
  printf 'ERROR [ci-local]: %s\n' "$*" >&2 || true
  exit 2
}

warn() {
  printf 'WARN [ci-local]: %s\n' "$*" >&2 || true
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

normalize_safe_home() {
  local out_var="$1" h="${HOME:-}"
  while [[ "$h" == *"//"* ]]; do
    h="${h//\/\//\/}"
  done
  while [[ "$h" != "/" && "$h" == */ ]]; do
    h="${h%/}"
  done
  if [[ -n "$h" \
    && "$h" == /* \
    && "$h" != "/" \
    && "$h" != *:* \
    && "$h" != *$'\n'* \
    && "$h" != *$'\r'* \
    && "${h}/" != *"/./"* \
    && "${h}/" != *"/../"* \
    && ! -L "$h" \
    && -d "$h" ]]; then
    printf -v "$out_var" '%s' "$h"
    return 0
  fi
  return 1
}

bootstrap_path() {
  local new_path="" entry entry_norm rest home_clean=""
  local caller_valid=0
  local -a preferred=()
  local -a deferred_shims=()
  local -a home_deferred_shims=()
  if normalize_safe_home home_clean; then
    preferred=(
      "$home_clean/.local/bin"
      "$home_clean/.bun/bin"
      "$home_clean/.cargo/bin"
      "$home_clean/.local/share/pnpm"
    )
    for entry in \
      "$home_clean/.vite-plus/bin" \
      "$home_clean/.local/share/mise/shims" \
      "$home_clean/.asdf/shims"; do
      if [[ -d "$entry" ]]; then
        home_deferred_shims+=("$entry")
      fi
    done
  fi
  for entry in "${preferred[@]+"${preferred[@]}"}"; do
    if [[ -d "$entry" ]]; then
      case ":${new_path}:" in
        *":$entry:"*) ;;
        *) new_path="${new_path:+$new_path:}$entry" ;;
      esac
    fi
  done
  rest="${PATH:-}"
  if [[ -n "$rest" ]]; then
    rest="${rest}:"
    while [[ -n "$rest" ]]; do
      entry="${rest%%:*}"
      rest="${rest#*:}"
      # Drop empty, relative/CWD, CR/LF, root, or '/.'/'/..' entries so tools
      # never resolve from CWD or tainted PATH segments.
      [[ -n "$entry" && "$entry" == /* && "$entry" != *$'\n'* && "$entry" != *$'\r'* ]] || continue
      entry_norm="$entry"
      while [[ "$entry_norm" == *"//"* ]]; do
        entry_norm="${entry_norm//\/\//\/}"
      done
      while [[ "$entry_norm" != "/" && "$entry_norm" == */ ]]; do
        entry_norm="${entry_norm%/}"
      done
      [[ "$entry_norm" != "/" \
        && "${entry_norm}/" != *"/./"* \
        && "${entry_norm}/" != *"/../"* ]] || continue
      caller_valid=1
      case "$entry_norm" in
        */mise/shims|*/.asdf/shims|*/asdf/shims|*/.vite-plus/bin)
          deferred_shims+=("$entry_norm")
          continue
          ;;
      esac
      case ":${new_path}:" in
        *":$entry_norm:"*) ;;
        *) new_path="${new_path:+$new_path:}$entry_norm" ;;
      esac
    done
  fi
  # Only fall back to /usr/bin:/bin when caller supplied zero valid absolute PATH
  # entries, preserving explicit allowlist PATHs while preventing PATH="" (CWD)
  # or missing core tools (e.g. cat in --help). Append before deferred shims.
  if (( caller_valid == 0 )); then
    for entry in /usr/bin /bin; do
      case ":${new_path}:" in
        *":$entry:"*) ;;
        *) new_path="${new_path:+$new_path:}$entry" ;;
      esac
    done
  fi
  for entry in "${deferred_shims[@]+"${deferred_shims[@]}"}" "${home_deferred_shims[@]+"${home_deferred_shims[@]}"}"; do
    case ":${new_path}:" in
      *":$entry:"*) ;;
      *) new_path="${new_path:+$new_path:}$entry" ;;
    esac
  done
  export PATH="$new_path"
}

# Resolve an executable regular file (or symlink to one) on PATH using pure Bash.
# Rejects relative paths, CR/LF, root, '.'/'..' segments, non-executable files,
# directories, and FIFOs (without opening/hanging on FIFOs), skipping invalid
# leading entries to locate a valid executable later on PATH.
resolve_exec() {
  local name="$1" rest="${PATH:-}" d d_norm cand
  [[ -n "$name" && "$name" != */* && -n "$rest" ]] || return 1
  rest="${rest}:"
  while [[ -n "$rest" ]]; do
    d="${rest%%:*}"
    rest="${rest#*:}"
    [[ -n "$d" && "$d" == /* && "$d" != *$'\n'* && "$d" != *$'\r'* ]] || continue
    d_norm="$d"
    while [[ "$d_norm" == *"//"* ]]; do
      d_norm="${d_norm//\/\//\/}"
    done
    while [[ "$d_norm" != "/" && "$d_norm" == */ ]]; do
      d_norm="${d_norm%/}"
    done
    [[ "$d_norm" != "/" \
      && "${d_norm}/" != *"/./"* \
      && "${d_norm}/" != *"/../"* ]] || continue
    cand="$d_norm/$name"
    if [[ -f "$cand" && -x "$cand" ]]; then
      printf '%s' "$cand"
      return 0
    fi
  done
  return 1
}

READLINK_BIN=""
_init_readlink_bin() {
  READLINK_BIN=""
  if [[ -f /usr/bin/readlink && -x /usr/bin/readlink ]]; then
    READLINK_BIN="/usr/bin/readlink"
    return 0
  elif [[ -f /bin/readlink && -x /bin/readlink ]]; then
    READLINK_BIN="/bin/readlink"
    return 0
  fi
  local rest="${PATH:-}" d d_norm cand
  [[ -n "$rest" ]] || return 0
  rest="${rest}:"
  while [[ -n "$rest" ]]; do
    d="${rest%%:*}"
    rest="${rest#*:}"
    [[ -n "$d" && "$d" == /* && "$d" != *$'\n'* && "$d" != *$'\r'* ]] || continue
    d_norm="$d"
    while [[ "$d_norm" == *"//"* ]]; do
      d_norm="${d_norm//\/\//\/}"
    done
    while [[ "$d_norm" != "/" && "$d_norm" == */ ]]; do
      d_norm="${d_norm%/}"
    done
    [[ "$d_norm" != "/" \
      && "${d_norm}/" != *"/./"* \
      && "${d_norm}/" != *"/../"* ]] || continue
    case "$d_norm" in
      */mise/shims|*/.asdf/shims|*/asdf/shims|*/.vite-plus/bin) continue ;;
    esac
    cand="$d_norm/readlink"
    if [[ -f "$cand" && -x "$cand" && ! -L "$cand" ]]; then
      READLINK_BIN="$cand"
      return 0
    fi
  done
  return 0
}

is_valid_nonshim_bin() {
  local p="$1" p_norm="" resolved=""
  [[ -n "$p" && "$p" == /* && "$p" != *$'\n'* && "$p" != *$'\r'* && -f "$p" && -x "$p" ]] || return 1
  p_norm="$p"
  while [[ "$p_norm" == *"//"* ]]; do
    p_norm="${p_norm//\/\//\/}"
  done
  [[ "${p_norm}/" != *"/./"* && "${p_norm}/" != *"/../"* ]] || return 1
  case "$p_norm" in
    */mise/shims/*|*/.asdf/shims/*|*/asdf/shims/*|*/.vite-plus/bin/*) return 1 ;;
  esac
  if [[ -n "$READLINK_BIN" ]]; then
    resolved="$("$READLINK_BIN" -f -- "$p" 2>/dev/null || true)"
    [[ -n "$resolved" && "$resolved" == /* && "$resolved" != *$'\n'* && "$resolved" != *$'\r'* && -f "$resolved" && -x "$resolved" ]] || return 1
    case "$resolved" in
      */mise/shims/*|*/.asdf/shims/*|*/asdf/shims/*|*/.vite-plus/bin/*) return 1 ;;
    esac
    case "${resolved##*/}" in
      mise|asdf|vp) return 1 ;;
    esac
  else
    [[ ! -L "$p" ]] || return 1
  fi
  return 0
}

resolve_nonshim() {
  local name="$1" rest="${PATH:-}" d d_norm cand
  [[ -n "$name" && "$name" != */* && -n "$rest" ]] || return 1
  rest="${rest}:"
  while [[ -n "$rest" ]]; do
    d="${rest%%:*}"
    rest="${rest#*:}"
    [[ -n "$d" && "$d" == /* && "$d" != *$'\n'* && "$d" != *$'\r'* ]] || continue
    d_norm="$d"
    while [[ "$d_norm" == *"//"* ]]; do
      d_norm="${d_norm//\/\//\/}"
    done
    while [[ "$d_norm" != "/" && "$d_norm" == */ ]]; do
      d_norm="${d_norm%/}"
    done
    [[ "$d_norm" != "/" \
      && "${d_norm}/" != *"/./"* \
      && "${d_norm}/" != *"/../"* ]] || continue
    case "$d_norm" in
      */mise/shims|*/.asdf/shims|*/asdf/shims|*/.vite-plus/bin) continue ;;
    esac
    cand="$d_norm/$name"
    if is_valid_nonshim_bin "$cand"; then
      printf '%s' "$cand"
      return 0
    fi
  done
  return 1
}

resolve_python3() {
  PYTHON3_BIN="$(resolve_nonshim python3)" \
    || die "Required non-shim tool not found on PATH: python3"
}

resolve_gitleaks() {
  resolve_nonshim gitleaks
}

mem_field_mb() {
  local key="$1" k="" v="" _rest=""
  if [[ -r /proc/meminfo ]]; then
    while IFS=$' \t' read -r k v _rest || [[ -n "$k" ]]; do
      if [[ "$k" == "${key}:" && "$v" =~ ^[0-9]+$ ]]; then
        printf '%d\n' "$((10#$v / 1024))"
        return 0
      fi
    done < /proc/meminfo
  fi
  printf '0\n'
}

# Sanitize PATH (drop relative/CWD/CR/LF entries, defer shims, guard colon/CR/LF/
# dot/'//'/symlink HOME) before invoking any external binary such as cat (in usage).
bootstrap_path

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
BASE_TMPDIR=""
CLEANUP_DONE=0
FIND_BIN=""
safe_rm_dir() {
  local d="$1"
  if [[ -n "$d" && "$d" == /* && "$d" != "/" && ! -L "$d" && -d "$d" ]]; then
    "${FIND_BIN:-/usr/bin/find}" "$d" -type d ! -perm -u+rwx -exec chmod u+rwx -- {} + 2>/dev/null || true
    rm -rf -- "$d"
  fi
}
cleanup() {
  local rc=$?
  trap '' INT TERM HUP
  set +e
  if (( CLEANUP_DONE == 1 )); then
    return "$rc"
  fi
  CLEANUP_DONE=1
  safe_rm_dir "${CI_WORK:-}"
  safe_rm_dir "${CI_TMPDIR:-}"
  return "$rc"
}
on_signal() {
  local sig_rc="$1"
  trap '' INT TERM HUP
  set +e
  cleanup
  exit "$sig_rc"
}
trap cleanup EXIT
trap 'on_signal 130' INT
trap 'on_signal 143' TERM
trap 'on_signal 129' HUP

PYTHON3_BIN=""
ENV_BIN=""
MKTEMP_BIN=""
DIRNAME_BIN=""
STAT_BIN=""
GIT_BIN=""
GITLEAKS_BIN=""
BASH_BIN=""
CARGO_BIN=""

_init_readlink_bin
resolve_python3

if [[ -f /usr/bin/env && -x /usr/bin/env ]]; then
  ENV_BIN="/usr/bin/env"
elif [[ -f /bin/env && -x /bin/env ]]; then
  ENV_BIN="/bin/env"
elif ENV_BIN="$(resolve_nonshim env)"; then
  :
else
  die "Required tool not found on PATH: env"
fi

FIND_BIN="$(resolve_nonshim find)" || die "Required tool not found on PATH: find"
MKTEMP_BIN="$(resolve_nonshim mktemp)" || die "Required tool not found on PATH: mktemp"
DIRNAME_BIN="$(resolve_nonshim dirname)" || die "Required tool not found on PATH: dirname"
STAT_BIN="$(resolve_nonshim stat || true)"

# Validate directory paths via Python (trailing-slash, lstat('/sym/.'), '..'
# symlink-traversal, newline, writability, and ancestor-symlink safe; uses direct
# os.write(2, ...) + warnings.showwarning direct-FD-2 hook so 2>&- (EBADF) or
# broken-pipe (EPIPE) stderr never triggers CPython exit 120).
validate_dir_py() {
  local mode="$1" raw="$2" label="$3"
  "$PYTHON3_BIN" -I -B - "$mode" "$raw" "$label" <<'PY'
import os
import stat
import sys
import warnings


def err_write(msg):
    try:
        view = memoryview(msg.encode("utf-8", "replace"))
        while view:
            n = os.write(2, view)
            if n <= 0:
                break
            view = view[n:]
    except OSError:
        pass


_orig_showwarning = warnings.showwarning


def _showwarning(message, category, filename, lineno, file=None, line=None):
    if file is None:
        err_write(warnings.formatwarning(message, category, filename, lineno, line))
    else:
        _orig_showwarning(message, category, filename, lineno, file=file, line=line)


warnings.showwarning = _showwarning


def fail(msg):
    err_write(f"ERROR [ci-local]: {msg}\n")
    sys.exit(1)


mode, raw, label = sys.argv[1], sys.argv[2], sys.argv[3]
if not raw:
    fail(f"{label} is empty")
if "\n" in raw or "\r" in raw:
    fail(f"refusing newline in {label}")

trimmed = raw.rstrip("/") or "/"
if trimmed == "/":
    fail(f"refusing root directory as {label}")

if mode == "tmpdir":
    if not os.path.isabs(trimmed):
        fail(f"{label} must be an absolute path: {raw}")
    parts = [p for p in trimmed.split("/") if p]
    if "." in parts:
        fail(f"refusing '.' component in {label}: {raw}")
    if ".." in parts:
        fail(f"refusing '..' component in {label}: {raw}")
    cur = ""
    st = None
    for part in parts:
        cur = f"{cur}/{part}"
        try:
            st = os.lstat(cur)
        except OSError as exc:
            fail(f"{label} path inaccessible ({cur}): {exc}")
        if stat.S_ISLNK(st.st_mode):
            fail(f"refusing symlinked {label} or symlink component: {raw} ({cur})")
    if st is None or not stat.S_ISDIR(st.st_mode):
        fail(f"{label} is not a directory: {raw}")
    try:
        canon = os.path.realpath(trimmed, strict=True)
    except OSError as exc:
        fail(f"failed to canonicalize {label}: {raw} ({exc})")
    norm = os.path.normpath(trimmed)
    if "\n" in canon or "\r" in canon:
        fail(f"refusing newline in canonical {label}")
    if canon != norm or canon == "/":
        fail(f"refusing {label} resolving through symlink or root: {raw} -> {canon}")
    if not os.access(canon, os.R_OK | os.W_OK | os.X_OK):
        fail(f"{label} is not readable/writable/searchable: {raw}")
    sys.stdout.write(canon)
elif mode in ("absdir", "dir"):
    parts = [p for p in trimmed.split("/") if p]
    if mode == "absdir":
        if not os.path.isabs(trimmed):
            fail(f"{label} must be an absolute path: {raw}")
        if "." in parts:
            fail(f"refusing '.' component in {label}: {raw}")
        if ".." in parts:
            fail(f"refusing '..' component in {label}: {raw}")
    else:
        if os.path.isabs(trimmed):
            if "." in parts:
                fail(f"refusing '.' component in {label}: {raw}")
            if ".." in parts:
                fail(f"refusing '..' component in {label}: {raw}")
        elif trimmed != ".":
            check_parts = parts[1:] if parts and parts[0] == "." else parts
            if "." in check_parts:
                fail(f"refusing '.' component in {label}: {raw}")
            seen_non_dotdot = False
            for part in check_parts:
                if part == "..":
                    if seen_non_dotdot:
                        fail(f"refusing '..' component in {label}: {raw}")
                else:
                    seen_non_dotdot = True
    try:
        st = os.lstat(trimmed)
    except OSError as exc:
        fail(f"{label} does not exist: {raw} ({exc})")
    if stat.S_ISLNK(st.st_mode):
        fail(f"refusing symlink {label}: {raw}")
    if not stat.S_ISDIR(st.st_mode):
        fail(f"{label} is not a directory: {raw}")
    try:
        canon = os.path.realpath(trimmed, strict=True)
    except OSError as exc:
        fail(f"failed to canonicalize {label}: {raw} ({exc})")
    if "\n" in canon or "\r" in canon:
        fail(f"refusing newline in canonical {label}")
    if canon == "/":
        fail(f"refusing root directory as {label}")
    sys.stdout.write(canon)
else:
    fail(f"unknown validation mode: {mode}")
PY
}

# Validate core directories + $0/script parity + recursion guard + optional
# caller TMPDIR in one Python invocation (zero post-startup process substitutions).
validate_startup_paths_py() {
  "$PYTHON3_BIN" -I -B - \
    "${HOME:-}" \
    "$SCRIPT_PARENT" \
    "$INVOKED_PARENT" \
    "${FLEET_CI_REPO_DIR:-}" \
    "${_EDITBAY_CI_ACTIVE_REPO:-}" \
    "${TMPDIR:-}" <<'PY'
import os
import stat
import sys
import warnings

raw_home, script_parent, invoked_parent, raw_fleet_repo, raw_active_repo, raw_tmpdir = sys.argv[1:7]


def err_write(msg):
    try:
        view = memoryview(msg.encode("utf-8", "replace"))
        while view:
            n = os.write(2, view)
            if n <= 0:
                break
            view = view[n:]
    except OSError:
        pass


_orig_showwarning = warnings.showwarning


def _showwarning(message, category, filename, lineno, file=None, line=None):
    if file is None:
        err_write(warnings.formatwarning(message, category, filename, lineno, line))
    else:
        _orig_showwarning(message, category, filename, lineno, file=file, line=line)


warnings.showwarning = _showwarning


def die(msg):
    err_write(f"ERROR [ci-local]: {msg}\n")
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
        if "." in parts:
            die(f"refusing '.' component in {label}: {raw}")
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
        try:
            canon = os.path.realpath(trimmed, strict=True)
        except OSError as exc:
            die(f"failed to canonicalize {label}: {raw} ({exc})")
        norm = os.path.normpath(trimmed)
        if "\n" in canon or "\r" in canon:
            die(f"refusing newline in canonical {label}")
        if canon != norm or canon == "/":
            die(f"refusing {label} resolving through symlink or root: {raw} -> {canon}")
        if not os.access(canon, os.R_OK | os.W_OK | os.X_OK):
            die(f"{label} is not readable/writable/searchable: {raw}")
        return canon

    parts = [p for p in trimmed.split("/") if p]
    if mode == "absdir":
        if not os.path.isabs(trimmed):
            die(f"{label} must be an absolute path: {raw}")
        if "." in parts:
            die(f"refusing '.' component in {label}: {raw}")
        if ".." in parts:
            die(f"refusing '..' component in {label}: {raw}")
    else:
        if os.path.isabs(trimmed):
            if "." in parts:
                die(f"refusing '.' component in {label}: {raw}")
            if ".." in parts:
                die(f"refusing '..' component in {label}: {raw}")
        elif trimmed != ".":
            check_parts = parts[1:] if parts and parts[0] == "." else parts
            if "." in check_parts:
                die(f"refusing '.' component in {label}: {raw}")
            seen_non_dotdot = False
            for part in check_parts:
                if part == "..":
                    if seen_non_dotdot:
                        die(f"refusing '..' component in {label}: {raw}")
                else:
                    seen_non_dotdot = True
    try:
        st = os.lstat(trimmed)
    except OSError as exc:
        die(f"{label} does not exist: {raw} ({exc})")
    if stat.S_ISLNK(st.st_mode):
        die(f"refusing symlink {label}: {raw}")
    if not stat.S_ISDIR(st.st_mode):
        die(f"{label} is not a directory: {raw}")
    try:
        canon = os.path.realpath(trimmed, strict=True)
    except OSError as exc:
        die(f"failed to canonicalize {label}: {raw} ({exc})")
    if "\n" in canon or "\r" in canon:
        die(f"refusing newline in canonical {label}")
    if canon == "/":
        die(f"refusing root directory as {label}")
    return canon


script_dir = check_dir("dir", script_parent, "script directory")
invoked_dir = check_dir("dir", invoked_parent, "invoked script directory")
if invoked_dir != script_dir:
    die(f"Invoked script directory ({invoked_dir}) does not match script directory ({script_dir})")

script_repo_dir = check_dir("dir", os.path.dirname(script_dir), "script repository directory")
repo_dir = check_dir("dir", raw_fleet_repo, "FLEET_CI_REPO_DIR") if raw_fleet_repo else script_repo_dir

if raw_active_repo:
    active_norm = os.path.normpath(raw_active_repo.rstrip("/") or "/")
    if active_norm == repo_dir:
        die(f"Refusing nested recursive invocation on {repo_dir}")

canon_home = check_dir("absdir", raw_home, "HOME")

tmp_canon = ""
if raw_tmpdir:
    tmp_canon = check_dir("tmpdir", raw_tmpdir, "TMPDIR")
    if tmp_canon == repo_dir or tmp_canon.startswith(repo_dir + "/"):
        die(f"Refusing TMPDIR inside repository directory: {tmp_canon} (repo: {repo_dir})")

sys.stdout.write(
    f"{canon_home}\n{script_dir}\n{script_repo_dir}\n{repo_dir}\n{tmp_canon}\n__EDITBAY_PATHS_END__\n"
)
PY
}

# Guard against symlinked script or parent directory (including Bash 5.3
# BASHOPTS=bash_source_fullpath, which pre-dereferences BASH_SOURCE[0] while $0
# retains the un-dereferenced invoked path).
SCRIPT_SOURCE="${BASH_SOURCE[0]:-}"
[[ -n "$SCRIPT_SOURCE" \
  && "$SCRIPT_SOURCE" != *$'\n'* \
  && "$SCRIPT_SOURCE" != *$'\r'* \
  && "$SCRIPT_SOURCE" != */ \
  && -f "$SCRIPT_SOURCE" \
  && ! -L "$SCRIPT_SOURCE" ]] || die "Refusing missing or symlinked script path: $SCRIPT_SOURCE"
SCRIPT_PARENT="$("$DIRNAME_BIN" -- "$SCRIPT_SOURCE")"

INVOKED_SCRIPT="${0:-}"
[[ -n "$INVOKED_SCRIPT" \
  && "$INVOKED_SCRIPT" != *$'\n'* \
  && "$INVOKED_SCRIPT" != *$'\r'* \
  && "$INVOKED_SCRIPT" != */ \
  && -f "$INVOKED_SCRIPT" \
  && ! -L "$INVOKED_SCRIPT" ]] || die "Refusing missing or symlinked invoked script path: $INVOKED_SCRIPT"
INVOKED_PARENT="$("$DIRNAME_BIN" -- "$INVOKED_SCRIPT")"

# Read batched validated paths via command substitution (zero post-startup procsubs;
# preserve exact exit code so CPython exit 120 is never masked).
CANON_HOME=""
SCRIPT_DIR=""
SCRIPT_REPO_DIR=""
REPO_DIR=""
tmp_canon=""
_py_rc=0
_paths_out="$(validate_startup_paths_py)" || _py_rc=$?
(( _py_rc == 0 )) || exit "$_py_rc"
_paths_rest="$_paths_out"
[[ "$_paths_rest" == *$'\n'* ]] || die "Failed to parse validated startup paths"
CANON_HOME="${_paths_rest%%$'\n'*}"; _paths_rest="${_paths_rest#*$'\n'}"
[[ "$_paths_rest" == *$'\n'* ]] || die "Failed to parse validated startup paths"
SCRIPT_DIR="${_paths_rest%%$'\n'*}"; _paths_rest="${_paths_rest#*$'\n'}"
[[ "$_paths_rest" == *$'\n'* ]] || die "Failed to parse validated startup paths"
SCRIPT_REPO_DIR="${_paths_rest%%$'\n'*}"; _paths_rest="${_paths_rest#*$'\n'}"
[[ "$_paths_rest" == *$'\n'* ]] || die "Failed to parse validated startup paths"
REPO_DIR="${_paths_rest%%$'\n'*}"; _paths_rest="${_paths_rest#*$'\n'}"
[[ "$_paths_rest" == *$'\n'* ]] || die "Failed to parse validated startup paths"
tmp_canon="${_paths_rest%%$'\n'*}"; _paths_rest="${_paths_rest#*$'\n'}"
if [[ "$_paths_rest" != "__EDITBAY_PATHS_END__" \
  || "$CANON_HOME" != /* \
  || "$SCRIPT_DIR" != /* \
  || "$SCRIPT_REPO_DIR" != /* \
  || "$REPO_DIR" != /* \
  || ( -n "$tmp_canon" && "$tmp_canon" != /* ) ]]; then
  die "Failed to parse validated startup paths"
fi
builtin unset -v -- _paths_out _paths_rest _py_rc

export _EDITBAY_CI_ACTIVE_REPO="$REPO_DIR"

# Disk-backed BASE_TMPDIR strictly inside canonical $HOME (avoid RAM-backed /tmp
# tmpfs and satisfy EditBay Rust tests asserting temp paths start under /home).
# Fail closed on any invalid, symlinked, ancestor-symlinked, relative, '.'/'..',
# '/', unwritable, or in-repo TMPDIR. Never delete caller's adopted TMPDIR, and
# isolate child TMPDIR/TMP/TEMP inside $CI_WORK/tmp.
use_caller_tmp=0
if [[ -n "$tmp_canon" && "$tmp_canon" == "$CANON_HOME/"* ]]; then
  tmp_fs=""
  if [[ -n "$STAT_BIN" ]]; then
    tmp_fs="$(LC_ALL=C "$STAT_BIN" -f -c '%T' -- "$tmp_canon" 2>/dev/null || true)"
  fi
  if [[ -n "$tmp_fs" && "$tmp_fs" != "tmpfs" && "$tmp_fs" != "ramfs" ]]; then
    BASE_TMPDIR="$tmp_canon"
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
  _py_rc=0
  cache_canon="$(validate_dir_py tmpdir "$cache_dir" "cache directory")" || _py_rc=$?
  (( _py_rc == 0 )) || exit "$_py_rc"
  builtin unset -v -- _py_rc
  if [[ "$cache_canon" == "$REPO_DIR" || "$cache_canon" == "$REPO_DIR/"* ]]; then
    die "Refusing cache directory inside repository directory: $cache_canon"
  fi
  old_umask="$(umask)"
  umask 077
  _mk_rc=0
  _mk_dir="$("$MKTEMP_BIN" -d -- "$cache_canon/editbay-ci.XXXXXX")" || _mk_rc=$?
  umask "$old_umask"
  if (( _mk_rc != 0 )) \
    || [[ -z "$_mk_dir" \
    || "$_mk_dir" == *$'\n'* \
    || "$_mk_dir" == *$'\r'* \
    || "$_mk_dir" != "$cache_canon/editbay-ci."?* \
    || "${_mk_dir#"$cache_canon/"}" == */* \
    || "$_mk_dir" == "/" \
    || ! -d "$_mk_dir" \
    || -L "$_mk_dir" ]]; then
    die "Failed to create private temporary directory"
  fi
  _py_rc=0
  _mk_canon="$(validate_dir_py tmpdir "$_mk_dir" "temporary directory")" || _py_rc=$?
  (( _py_rc == 0 )) || exit "$_py_rc"
  [[ "$_mk_canon" == "$_mk_dir" ]] || die "Failed to validate private temporary directory: $_mk_dir"
  if [[ "$_mk_dir" == "$REPO_DIR" || "$_mk_dir" == "$REPO_DIR/"* || "$REPO_DIR" == "$_mk_dir/"* ]]; then
    die "Refusing TMPDIR overlapping repository directory: $_mk_dir (repo: $REPO_DIR)"
  fi
  CI_TMPDIR="$_mk_dir"
  builtin unset -v -- _mk_dir _mk_rc _mk_canon _py_rc
  BASE_TMPDIR="$CI_TMPDIR"
fi
if [[ "$BASE_TMPDIR" == "$REPO_DIR" || "$BASE_TMPDIR" == "$REPO_DIR/"* ]]; then
  die "Refusing TMPDIR inside repository directory: $BASE_TMPDIR (repo: $REPO_DIR)"
fi

old_umask="$(umask)"
umask 077
_mk_rc=0
_mk_dir="$("$MKTEMP_BIN" -d -- "$BASE_TMPDIR/editbay-work.XXXXXX")" || _mk_rc=$?
if (( _mk_rc != 0 )) \
  || [[ -z "$_mk_dir" \
  || "$_mk_dir" == *$'\n'* \
  || "$_mk_dir" == *$'\r'* \
  || "$_mk_dir" != "$BASE_TMPDIR/editbay-work."?* \
  || "${_mk_dir#"$BASE_TMPDIR/"}" == */* \
  || "$_mk_dir" == "/" \
  || ! -d "$_mk_dir" \
  || -L "$_mk_dir" ]]; then
  umask "$old_umask"
  die "Failed to create private work directory"
fi
_py_rc=0
_mk_canon="$(validate_dir_py tmpdir "$_mk_dir" "CI work directory")" || _py_rc=$?
if (( _py_rc != 0 )); then
  umask "$old_umask"
  exit "$_py_rc"
fi
if [[ "$_mk_canon" != "$_mk_dir" ]]; then
  umask "$old_umask"
  die "Failed to validate private work directory: $_mk_dir"
fi
if [[ "$_mk_dir" == "$REPO_DIR" || "$_mk_dir" == "$REPO_DIR/"* || "$REPO_DIR" == "$_mk_dir/"* ]]; then
  umask "$old_umask"
  die "Refusing CI work directory overlapping repository directory: $_mk_dir (repo: $REPO_DIR)"
fi
CI_WORK="$_mk_dir"
builtin unset -v -- _mk_dir _mk_rc _mk_canon _py_rc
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

export TMPDIR="$CI_WORK/tmp"
export TMP="$CI_WORK/tmp"
export TEMP="$CI_WORK/tmp"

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

  GIT_BIN="$(resolve_nonshim git || true)"
  [[ -z "$GIT_BIN" || "$GIT_BIN" == /*/* ]] || die "Invalid GIT_BIN path: $GIT_BIN"
  local git_state_file="$CI_WORK/in-git-repo.state"
  local _py_rc=0
  "$PYTHON3_BIN" -I -B - "$REPO_DIR" "$PINNED_IGNORE" "$git_state_file" "$GIT_BIN" <<'PY' || _py_rc=$?
import hashlib
import os
import stat
import subprocess
import sys
import warnings


def err_write(msg):
    try:
        view = memoryview(msg.encode("utf-8", "replace"))
        while view:
            n = os.write(2, view)
            if n <= 0:
                break
            view = view[n:]
    except OSError:
        pass


_orig_showwarning = warnings.showwarning


def _showwarning(message, category, filename, lineno, file=None, line=None):
    if file is None:
        err_write(warnings.formatwarning(message, category, filename, lineno, line))
    else:
        _orig_showwarning(message, category, filename, lineno, file=file, line=line)


warnings.showwarning = _showwarning


def die(msg):
    err_write(f"ERROR [ci-local]: {msg}\n")
    sys.exit(1)


if not (hasattr(os, "O_NOFOLLOW") and hasattr(os, "O_DIRECTORY") and hasattr(os, "O_NONBLOCK")):
    die("os.O_NOFOLLOW/O_DIRECTORY/O_NONBLOCK are required for policy verification")

repo_dir, pinned_out, git_state_out, git_bin = sys.argv[1:5]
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


def write_private_file(path, payload):
    try:
        os.unlink(path)
    except FileNotFoundError:
        pass
    except OSError as exc:
        die(f"failed to clear private work file {path}: {exc}")
    fd = -1
    try:
        fd = os.open(path, dst_flags, 0o600)
        with os.fdopen(fd, "wb", closefd=True) as out_f:
            fd = -1
            out_f.write(payload)
    except OSError as exc:
        die(f"failed to write private work file {path}: {exc}")
    finally:
        if fd >= 0:
            os.close(fd)


def run_git_checked(args, label):
    try:
        proc = subprocess.run([git_bin, *args], capture_output=True)
    except OSError as exc:
        die(f"{label} failed to execute git: {exc}")
    if proc.returncode != 0:
        err = proc.stderr.decode("utf-8", errors="replace").strip()
        detail = f": {err}" if err else ""
        die(f"{label} failed (exit {proc.returncode}){detail}")
    return proc.stdout


# Single-pass dir_fd + O_NOFOLLOW working-tree walk (closes directory-swap TOCTOU).
bad_toml = []
nested_ignore = []


def scan_overrides(cur_fd, rel_prefix, is_root):
    subdirs = []
    try:
        with os.scandir(cur_fd) as it:
            for entry in it:
                name = entry.name
                rel = f"{rel_prefix}/{name}" if rel_prefix else name
                if name == ".gitleaks.toml":
                    bad_toml.append(f"./{rel}")
                    continue
                if name == ".gitleaksignore":
                    if not is_root:
                        nested_ignore.append(f"./{rel}")
                    continue
                try:
                    st_e = os.lstat(name, dir_fd=cur_fd)
                except OSError as exc:
                    die(f"failed to inspect working-tree entry during override scan: {rel} ({exc})")
                if stat.S_ISDIR(st_e.st_mode):
                    if name == ".git" or (is_root and name in ("target", "artifacts")):
                        continue
                    subdirs.append((name, rel))
    except OSError as exc:
        die(f"failed to scan repository directory during override check ({rel_prefix or '.'}): {exc}")

    for sub_name, sub_rel in subdirs:
        sub_fd = -1
        try:
            sub_fd = os.open(sub_name, dir_flags, dir_fd=cur_fd)
            scan_overrides(sub_fd, sub_rel, False)
        except OSError as exc:
            die(f"refusing inaccessible or symlinked directory during override scan: {sub_rel} ({exc})")
        finally:
            if sub_fd >= 0:
                os.close(sub_fd)


def read_regular_nofollow(root_fd, rel):
    parts = rel.split("/")
    cur_fd = root_fd
    leaf_fd = -1
    try:
        for comp in parts[:-1]:
            try:
                next_fd = os.open(comp, dir_flags, dir_fd=cur_fd)
            except OSError as exc:
                die(f"refusing missing or symlinked ancestor directory '{comp}' for {rel}: {exc}")
            if cur_fd != root_fd:
                os.close(cur_fd)
            cur_fd = next_fd

        try:
            leaf_fd = os.open(parts[-1], leaf_flags, dir_fd=cur_fd)
        except OSError as exc:
            die(f"pinned file missing or symlink: {rel} ({exc})")

        try:
            st_fd = os.fstat(leaf_fd)
        except OSError as exc:
            die(f"failed to stat pinned file {rel}: {exc}")
        if not stat.S_ISREG(st_fd.st_mode):
            die(f"pinned file is not regular: {rel}")

        full = os.path.join(repo_dir, *parts)
        try:
            canon = os.path.realpath(full, strict=True)
            st_canon = os.lstat(canon)
        except OSError as exc:
            die(f"failed to canonicalize pinned file {rel}: {exc}")
        if canon != os.path.normpath(full) or not canon.startswith(repo_prefix):
            die(f"pinned file resolves outside repo or via symlink: {rel} -> {canon}")
        if (st_fd.st_dev, st_fd.st_ino) != (st_canon.st_dev, st_canon.st_ino):
            die(f"pinned file inode changed during verification: {rel}")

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
        die(f"Refusing CR byte in {label}")
    if b"\x00" in raw:
        die(f"Refusing NUL byte in {label}")
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        die(f"Refusing invalid UTF-8 in {label}: {exc}")
    entries = []
    for line in text.split("\n"):
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        entries.append(stripped)
    if len(entries) != len(set(entries)) or set(entries) != set(expected_ignores):
        die(f"Unexpected {label} entries.\nExpected: {expected_ignores}\nActual:   {entries}")


root_fd = -1
in_git_repo = 0
try:
    try:
        root_fd = os.open(repo_dir, dir_flags)
    except OSError as exc:
        die(f"failed to open repository root directory {repo_dir}: {exc}")
    scan_overrides(root_fd, "", True)
    if bad_toml:
        err_write("ERROR [ci-local]: Refusing forbidden .gitleaks.toml override file(s):\n")
        for p in bad_toml:
            err_write(f"{p}\n")
        sys.exit(1)
    if nested_ignore:
        err_write("ERROR [ci-local]: Refusing unexpected nested .gitleaksignore file(s):\n")
        for p in nested_ignore:
            err_write(f"{p}\n")
        sys.exit(1)

    ignore_raw = read_regular_nofollow(root_fd, ".gitleaksignore")
    validate_ignore_bytes(ignore_raw, ".gitleaksignore")

    for rel, expected_digest in pinned_sha256.items():
        data = read_regular_nofollow(root_fd, rel)
        actual_digest = hashlib.sha256(data).hexdigest()
        if actual_digest != expected_digest:
            die(f"Pinned evidence file digest mismatch for {rel}: got {actual_digest}, expected {expected_digest}")

    # Atomically replace $PINNED_IGNORE inside $CI_WORK with mode 0600 (O_CREAT|O_EXCL|O_NOFOLLOW).
    write_private_file(pinned_out, ignore_raw)

    # Detect git repository and verify git index + HEAD history pins in the same Python process.
    git_entry = os.path.join(repo_dir, ".git")
    try:
        st_git = os.lstat(".git", dir_fd=root_fd)
        has_git_entry = True
    except FileNotFoundError:
        st_git = None
        has_git_entry = False
    except OSError as exc:
        die(f"failed to inspect .git in repository root: {git_entry} ({exc})")

    if has_git_entry:
        if stat.S_ISLNK(st_git.st_mode):
            die(f"Refusing symlinked .git in repository root: {git_entry}")
        if not (stat.S_ISDIR(st_git.st_mode) or stat.S_ISREG(st_git.st_mode)):
            die(f"Refusing non-regular/non-directory .git in repository root: {git_entry}")
        if not git_bin:
            die("Repository contains .git but git is not found on PATH")
        if not git_bin.startswith("/") or "/" not in git_bin[1:]:
            die(f"Invalid GIT_BIN path: {git_bin}")
        try:
            top_proc = subprocess.run([git_bin, "rev-parse", "--show-toplevel"], capture_output=True, text=True)
        except OSError as exc:
            die(f"Failed to execute git while inspecting {repo_dir}: {exc}")
        if top_proc.returncode != 0:
            die(f"Failed to inspect git repository at {repo_dir}")
        git_top = top_proc.stdout
        if git_top.endswith("\n"):
            git_top = git_top[:-1]
        if "\n" in git_top or "\r" in git_top or not git_top:
            die("refusing invalid canonical git toplevel")
        trimmed_top = git_top.rstrip("/") or "/"
        if trimmed_top == "/":
            die(f"refusing root directory as git toplevel: {git_top}")
        top_parts = [p for p in trimmed_top.split("/") if p]
        if os.path.isabs(trimmed_top):
            if "." in top_parts:
                die(f"refusing '.' component in git toplevel: {git_top}")
            if ".." in top_parts:
                die(f"refusing '..' component in git toplevel: {git_top}")
        elif trimmed_top != ".":
            top_check = top_parts[1:] if top_parts and top_parts[0] == "." else top_parts
            if "." in top_check:
                die(f"refusing '.' component in git toplevel: {git_top}")
            seen_non_dotdot = False
            for part in top_check:
                if part == "..":
                    if seen_non_dotdot:
                        die(f"refusing '..' component in git toplevel: {git_top}")
                else:
                    seen_non_dotdot = True
        try:
            st_top = os.lstat(trimmed_top)
            if stat.S_ISLNK(st_top.st_mode) or not stat.S_ISDIR(st_top.st_mode):
                die(f"invalid git toplevel: {git_top}")
            canon_top = os.path.realpath(trimmed_top, strict=True)
        except OSError as exc:
            die(f"failed to inspect git toplevel {git_top}: {exc}")
        if canon_top != repo_dir:
            die(f"git toplevel ({canon_top}) does not match repository root ({repo_dir})")
        in_git_repo = 1

        # 1) Reject any tracked .gitleaks.toml anywhere or any nested tracked .gitleaksignore (even under target/artifacts).
        all_out = run_git_checked(["ls-files", "-z"], "git ls-files -z during gitleaks override check")
        bad_tracked = []
        for raw in all_out.split(b"\0"):
            if not raw:
                continue
            rel = raw.decode("utf-8", errors="replace")
            parts = rel.split("/")
            if ".gitleaks.toml" in parts:
                bad_tracked.append(rel)
            elif ".gitleaksignore" in parts and rel != ".gitleaksignore":
                bad_tracked.append(rel)
        if bad_tracked:
            err_write("ERROR [ci-local]: Unexpected tracked gitleaks override file in git index:\n")
            for item in bad_tracked:
                err_write(f"  {item}\n")
            sys.exit(1)

        # 2) Verify staged/index root .gitleaksignore is a single stage-0 regular file matching the exact 6-entry policy.
        ign_out = run_git_checked(["ls-files", "-s", "-z", "--", ".gitleaksignore"], "git ls-files -s -z .gitleaksignore")
        ign_entries = [e for e in ign_out.split(b"\0") if e]
        if len(ign_entries) != 1:
            die(f"Expected single stage-0 .gitleaksignore in git index (found {len(ign_entries)})")
        if b"\t" not in ign_entries[0]:
            die("Unexpected git ls-files -s output format for .gitleaksignore")
        meta_b, path_b = ign_entries[0].split(b"\t", 1)
        meta_fields = meta_b.decode("ascii", errors="replace").split()
        if len(meta_fields) != 3:
            die(f"Unexpected git index metadata for .gitleaksignore: {meta_b!r}")
        mode, _oid, stage = meta_fields
        if path_b != b".gitleaksignore" or stage != "0" or mode != "100644":
            die(f"Invalid git index entry for .gitleaksignore: mode={mode} stage={stage}")

        staged_ign = run_git_checked(["cat-file", "-p", ":.gitleaksignore"], "git cat-file -p :.gitleaksignore")
        validate_ignore_bytes(staged_ign, "staged .gitleaksignore")

        # 3) Verify pinned evidence files in git index and full HEAD history (including merged side branches).
        paths = list(pinned_oids.keys())
        ls_out = run_git_checked(["ls-files", "-s", "-z", "--", *paths], "git ls-files -s -z pinned evidence")
        seen = {}
        for raw in ls_out.split(b"\0"):
            if not raw:
                continue
            if b"\t" not in raw:
                die(f"Unexpected git ls-files -s output for pinned evidence: {raw!r}")
            meta_b, path_b = raw.split(b"\t", 1)
            path = path_b.decode("utf-8", errors="replace")
            meta_fields = meta_b.decode("ascii", errors="replace").split()
            if len(meta_fields) != 3:
                die(f"Unexpected git index metadata for pinned file {path}: {meta_b!r}")
            mode, oid, stage = meta_fields
            if stage != "0" or mode != "100644":
                die(f"Unexpected index mode/stage ({mode}/{stage}) for pinned file {path}")
            if path in seen:
                die(f"Duplicate index entry for pinned file {path}")
            if oid != pinned_oids.get(path):
                die(f"Staged/index blob OID mismatch for {path}: got {oid}, expected {pinned_oids.get(path)}")
            seen[path] = oid
        if set(seen.keys()) != set(pinned_oids.keys()):
            die(f"Missing pinned file(s) in git index: {sorted(set(pinned_oids) - set(seen))}")

        try:
            head_proc = subprocess.run([git_bin, "rev-parse", "--verify", "HEAD"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        except OSError as exc:
            die(f"Failed to execute git rev-parse --verify HEAD: {exc}")
        if head_proc.returncode == 0:
            log_out = run_git_checked(
                ["log", "-m", "--full-history", "--no-renames", "--format=", "--raw", "--no-abbrev", "HEAD", "--", *paths],
                "git log --raw pinned evidence history check",
            ).decode("utf-8", errors="replace")
            for line in log_out.split("\n"):
                if not line.startswith(":"):
                    continue
                if "\t" not in line:
                    die(f"Unexpected git log --raw line format: {line!r}")
                meta, path = line.split("\t", 1)
                if path not in pinned_oids:
                    die(f"Unexpected git log --raw path entry: {path!r}")
                fields = meta.lstrip(":").split()
                if len(fields) < 4:
                    die(f"Unexpected git log --raw metadata fields: {meta!r}")
                old_oid, new_oid = fields[2], fields[3]
                allowed = {zero_oid, pinned_oids[path]}
                if old_oid not in allowed or new_oid not in allowed:
                    die(f"Unpinned git history blob OID for {path}: old={old_oid} new={new_oid} (expected in {sorted(allowed)})")
finally:
    if root_fd >= 0:
        os.close(root_fd)

write_private_file(git_state_out, f"{in_git_repo}\n".encode("ascii"))
PY
  (( _py_rc == 0 )) || return "$_py_rc"
  [[ -f "$git_state_file" && ! -L "$git_state_file" ]] || die "Missing or symlinked git state file: $git_state_file"
  IFS= read -r IN_GIT_REPO < "$git_state_file"
  [[ "$IN_GIT_REPO" == "0" || "$IN_GIT_REPO" == "1" ]] || die "Invalid git repository state: $IN_GIT_REPO"

  printf 'Gitleaks policy verified: zero .gitleaks.toml, exact 6-entry .gitleaksignore, pinned evidence files intact.\n'
}

# Stage working-tree or non-git files into $CI_WORK/wt-scan using strict dual-dir_fd
# + O_NOFOLLOW traversal on BOTH source and destination, failing closed on ALL symlinks
# (zero-symlink repo policy), '..' traversal, absolute paths, symlink escapes, non-regular
# files, and inode swaps. Uses direct os.write(2, ...) + warnings.showwarning direct-FD-2
# hook so 2>&- (EBADF) or broken-pipe (EPIPE) stderr never triggers CPython exit 120.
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
import warnings


def err_write(msg):
    try:
        view = memoryview(msg.encode("utf-8", "replace"))
        while view:
            n = os.write(2, view)
            if n <= 0:
                break
            view = view[n:]
    except OSError:
        pass


_orig_showwarning = warnings.showwarning


def _showwarning(message, category, filename, lineno, file=None, line=None):
    if file is None:
        err_write(warnings.formatwarning(message, category, filename, lineno, line))
    else:
        _orig_showwarning(message, category, filename, lineno, file=file, line=line)


warnings.showwarning = _showwarning


def fail(msg):
    err_write(f"ERROR [ci-local]: {msg}\n")
    sys.exit(1)


if not (hasattr(os, "O_NOFOLLOW") and hasattr(os, "O_DIRECTORY") and hasattr(os, "O_NONBLOCK")):
    fail("os.O_NOFOLLOW/O_DIRECTORY/O_NONBLOCK are required for safe secret-scan staging")

mode, repo_dir, scan_dir, tracked_path, untracked_path = sys.argv[1:6]
repo_prefix = repo_dir + os.sep

heavy_top_dirs = {"target", "artifacts"}
heavy_nested_dirs = {".git"}


def read_nul_paths(path):
    if not path:
        return []
    try:
        with open(path, "rb") as f:
            raw = f.read()
    except OSError as exc:
        fail(f"failed to read path list {path}: {exc}")
    out = []
    for item in raw.split(b"\0"):
        if not item:
            continue
        rel = os.fsdecode(item)
        if rel.startswith("./"):
            rel = rel[2:]
        if not rel:
            fail("refusing empty relative path during secret scan")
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
        fail(f"refusing unsafe relative path during secret scan: {rel}")
    parts = rel.split("/")
    if any(p in ("", ".", "..") for p in parts):
        fail(f"refusing unsafe path component during secret scan: {rel}")
    if ".gitleaks.toml" in parts:
        fail(f"refusing .gitleaks.toml override file during secret scan: {rel}")
    if parts == [".gitleaksignore"]:
        try:
            st_ign = os.lstat(".gitleaksignore", dir_fd=root_fd)
        except OSError as exc:
            fail(f"failed to stat root .gitleaksignore during secret scan: {exc}")
        if not stat.S_ISREG(st_ign.st_mode):
            fail("refusing symlink or non-regular root .gitleaksignore during secret scan")
        return False
    if ".gitleaksignore" in parts:
        fail(f"refusing nested .gitleaksignore override file during secret scan: {rel}")

    cur_fd = root_fd
    dst_cur_fd = scan_root_fd
    leaf_fd = -1
    dst_fd = -1
    try:
        for comp in parts[:-1]:
            try:
                next_fd = os.open(comp, dir_flags, dir_fd=cur_fd)
            except OSError as exc:
                fail(f"refusing unsafe or symlinked directory component '{comp}' in {rel}: {exc}")
            if cur_fd != root_fd:
                os.close(cur_fd)
            cur_fd = next_fd

        try:
            leaf_fd = os.open(parts[-1], leaf_flags, dir_fd=cur_fd)
        except OSError as exc:
            fail(f"refusing symlink or unreadable file during secret scan: {rel} ({exc})")

        try:
            st_fd = os.fstat(leaf_fd)
        except OSError as exc:
            fail(f"failed to stat opened file during secret scan: {rel} ({exc})")
        if not stat.S_ISREG(st_fd.st_mode):
            fail(f"refusing non-regular file during secret scan: {rel}")

        full = os.path.join(repo_dir, *parts)
        try:
            canon = os.path.realpath(full, strict=True)
            st_canon = os.lstat(canon)
        except OSError as exc:
            fail(f"failed to canonicalize file during secret scan: {rel} ({exc})")
        if canon != os.path.normpath(full) or not canon.startswith(repo_prefix):
            fail(f"refusing file resolving outside repo or via symlink: {rel} -> {canon}")
        if (st_fd.st_dev, st_fd.st_ino) != (st_canon.st_dev, st_canon.st_ino):
            fail(f"refusing file whose inode changed during secret scan: {rel}")

        for comp in parts[:-1]:
            try:
                os.mkdir(comp, 0o700, dir_fd=dst_cur_fd)
            except FileExistsError:
                pass
            except OSError as exc:
                fail(f"failed to create scan subdir '{comp}' for {rel}: {exc}")
            try:
                next_dst_fd = os.open(comp, dir_flags, dir_fd=dst_cur_fd)
            except OSError as exc:
                fail(f"failed to open scan subdir '{comp}' for {rel}: {exc}")
            if dst_cur_fd != scan_root_fd:
                os.close(dst_cur_fd)
            dst_cur_fd = next_dst_fd

        try:
            dst_fd = os.open(parts[-1], dst_flags, 0o600, dir_fd=dst_cur_fd)
        except OSError as exc:
            fail(f"failed to create scan destination file for {rel}: {exc}")
        try:
            with os.fdopen(leaf_fd, "rb", closefd=True) as src:
                leaf_fd = -1
                with os.fdopen(dst_fd, "wb", closefd=True) as dst:
                    dst_fd = -1
                    shutil.copyfileobj(src, dst, length=1024 * 1024)
        except OSError as exc:
            fail(f"failed to copy file during secret scan: {rel} ({exc})")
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


root_fd = -1
scan_root_fd = -1
try:
    try:
        root_fd = os.open(repo_dir, dir_flags)
    except OSError as exc:
        fail(f"failed to open repository directory for secret scan: {exc}")
    try:
        scan_root_fd = os.open(scan_dir, dir_flags)
    except OSError as exc:
        fail(f"failed to open staging directory for secret scan: {exc}")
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

    def walk_tree(cur_fd, rel_prefix, is_root, special_only):
        added = 0
        subdirs = []
        try:
            with os.scandir(cur_fd) as it:
                for entry in it:
                    name = entry.name
                    rel = f"{rel_prefix}/{name}" if rel_prefix else name
                    try:
                        st_e = os.lstat(name, dir_fd=cur_fd)
                    except OSError as exc:
                        fail(f"failed to inspect entry during secret scan: {rel} ({exc})")
                    if stat.S_ISDIR(st_e.st_mode):
                        if name == ".git" or (is_root and name in heavy_top_dirs):
                            continue
                        subdirs.append((name, rel))
                    elif (not special_only) or (not (stat.S_ISREG(st_e.st_mode) or stat.S_ISLNK(st_e.st_mode))):
                        if rel not in seen:
                            seen.add(rel)
                            if stage_one(root_fd, scan_root_fd, rel):
                                added += 1
        except OSError as exc:
            fail(f"failed to scan directory during secret scan ({rel_prefix or '.'}): {exc}")

        for sub_name, sub_rel in subdirs:
            sub_fd = -1
            try:
                sub_fd = os.open(sub_name, dir_flags, dir_fd=cur_fd)
                added += walk_tree(sub_fd, sub_rel, False, special_only)
            except OSError as exc:
                fail(f"refusing unsafe or symlinked directory component '{sub_name}' in {sub_rel}: {exc}")
            finally:
                if sub_fd >= 0:
                    os.close(sub_fd)
        return added

    copied += walk_tree(root_fd, "", True, mode == "git")
finally:
    if scan_root_fd >= 0:
        os.close(scan_root_fd)
    if root_fd >= 0:
        os.close(root_fd)

sys.stdout.write(str(copied))
PY
}

run_gitleaks_git() {
  local ignore_path="$1"
  shift
  [[ -n "$GIT_BIN" && "$GIT_BIN" == /*/* ]] || die "Invalid GIT_BIN path: $GIT_BIN"
  local git_dir="${GIT_BIN%/*}"
  "$ENV_BIN" -u GITLEAKS_CONFIG -u GITLEAKS_CONFIG_TOML \
    PATH="${git_dir}${PATH:+:$PATH}" \
    TMPDIR="$CI_WORK/tmp" TMP="$CI_WORK/tmp" TEMP="$CI_WORK/tmp" \
    "$GITLEAKS_BIN" git --no-banner --no-color --redact --ignore-gitleaks-allow \
    --gitleaks-ignore-path "$ignore_path" "$@"
}

run_gitleaks_dir() {
  local ignore_path="$1"
  shift
  "$ENV_BIN" -u GITLEAKS_CONFIG -u GITLEAKS_CONFIG_TOML \
    TMPDIR="$CI_WORK/tmp" TMP="$CI_WORK/tmp" TEMP="$CI_WORK/tmp" \
    "$GITLEAKS_BIN" dir --max-archive-depth 2 --no-banner --no-color --redact \
    --ignore-gitleaks-allow --gitleaks-ignore-path "$ignore_path" "$@"
}

run_gitleaks_scan() {
  [[ ! -L "$CI_WORK/wt-scan" ]] || die "Refusing symlinked secret-scan staging directory: $CI_WORK/wt-scan"
  [[ -n "$GITLEAKS_BIN" ]] || die "gitleaks is required on PATH"
  safe_rm_dir "$CI_WORK/wt-scan"
  mkdir -p -m 700 -- "$CI_WORK/wt-scan"

  local scans_run=0
  local copied=0
  local _py_rc=0
  if (( IN_GIT_REPO == 1 )); then
    [[ -n "$GIT_BIN" ]] || die "Repository contains .git but git is not found on PATH"
    local staged_rc=0
    "$GIT_BIN" diff --cached --quiet -- || staged_rc=$?
    if (( staged_rc == 1 )); then
      printf 'Scanning staged changes with gitleaks...\n'
      run_gitleaks_git "$PINNED_IGNORE" --staged
      scans_run=$((scans_run + 1))
    elif (( staged_rc > 1 )); then
      die "git diff --cached --quiet failed with exit code $staged_rc"
    fi

    if "$GIT_BIN" rev-parse --verify HEAD >/dev/null 2>&1; then
      printf 'Scanning HEAD commit history with gitleaks...\n'
      run_gitleaks_git "$PINNED_IGNORE" --log-opts="HEAD"
      scans_run=$((scans_run + 1))
    fi

    local wt_tracked="$CI_WORK/wt-tracked.nul"
    local wt_untracked="$CI_WORK/wt-untracked.nul"
    rm -f -- "$wt_tracked" "$wt_untracked"
    "$GIT_BIN" diff --no-renames -z --name-only --diff-filter=d > "$wt_tracked" \
      || die "git diff failed during secret scan"
    "$GIT_BIN" ls-files -z --others --exclude-standard > "$wt_untracked" \
      || die "git ls-files failed during secret scan"

    _py_rc=0
    copied="$(copy_for_scan_batch git "$wt_tracked" "$wt_untracked")" || _py_rc=$?
    (( _py_rc == 0 )) || exit "$_py_rc"
    [[ "$copied" =~ ^[0-9]+$ ]] || die "Unexpected secret-scan staged file count: $copied"
    if (( copied > 0 )); then
      printf 'Scanning %d unstaged/untracked working-tree file(s) with gitleaks dir...\n' "$copied"
      run_gitleaks_dir "$EMPTY_IGNORE" -- "$CI_WORK/wt-scan"
      scans_run=$((scans_run + 1))
    fi

    (( scans_run > 0 )) || die "No commits, staged changes, or working-tree files were scanned by gitleaks in $REPO_DIR"
  else
    _py_rc=0
    copied="$(copy_for_scan_batch nongit "" "")" || _py_rc=$?
    (( _py_rc == 0 )) || exit "$_py_rc"
    [[ "$copied" =~ ^[0-9]+$ ]] || die "Unexpected secret-scan staged file count: $copied"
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
  GITLEAKS_BIN="$(resolve_gitleaks)" \
    || die "gitleaks is required on PATH (pass --skip-gitleaks or FLEET_CI_SKIP_GITLEAKS=1 outside strict mode to bypass)"
else
  warn "Skipping gitleaks secret scan (--skip-gitleaks / FLEET_CI_SKIP_GITLEAKS=1)"
fi

# Fail-fast required native build/test tools (git & gitleaks checked conditionally above).
BASH_BIN="$(resolve_nonshim bash)" || die "Required tool not found on PATH: bash"
CARGO_BIN="$(resolve_nonshim cargo)" || die "Required tool not found on PATH: cargo"
for tool in sh cc pkg-config ffmpeg ffprobe sha256sum; do
  resolve_nonshim "$tool" >/dev/null || die "Required tool not found on PATH: $tool"
done
"$CARGO_BIN" fmt --version >/dev/null 2>&1 || die "rustfmt component not available (cargo fmt --version failed)"
"$CARGO_BIN" clippy --version >/dev/null 2>&1 || die "clippy component not available (cargo clippy --version failed)"

declare -a cargo_lock_args=(--locked)
if (( CARGO_OFFLINE == 1 )); then
  cargo_lock_args=(--frozen)
fi

declare -a clippy_tail=()
if (( CLIPPY_DENY_WARNINGS == 1 )); then
  clippy_tail=(-- -D warnings)
fi

printf '[ci-local] repo=%s cargo=%s jobs=%s test_threads=%s lock=%s strict=%d gitleaks=%d tmpdir=%s mem_avail=%sMB swap_free=%sMB\n' \
  "$REPO_DIR" "$("$CARGO_BIN" --version)" "$CARGO_BUILD_JOBS" "$RUST_TEST_THREADS" \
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
    "$BASH_BIN" -n -- "$s"
    checked["$s"]=1
  done
  shopt -s nullglob
  for s in scripts/*.sh; do
    [[ -z "${checked["$s"]:-}" ]] || continue
    [[ -f "$s" && ! -L "$s" ]] || die "Refusing non-regular or symlinked script: $s"
    printf 'bash -n -- %s\n' "$s"
    "$BASH_BIN" -n -- "$s"
  done
  shopt -u nullglob

  # Guard consolidated autotests=false crates against silently orphaned Cargo test entrypoints.
  if [[ -e crates || -L crates ]]; then
    [[ ! -L crates ]] || die "Refusing symlinked crates directory"
    [[ -d crates ]] || die "crates path is not a directory"
    local _py_rc=0
    "$PYTHON3_BIN" -I -B - "$REPO_DIR" <<'PY' || _py_rc=$?
import os
import posixpath
import re
import stat
import sys
import tomllib
import warnings


def err_write(msg):
    try:
        view = memoryview(msg.encode("utf-8", "replace"))
        while view:
            n = os.write(2, view)
            if n <= 0:
                break
            view = view[n:]
    except OSError:
        pass


_orig_showwarning = warnings.showwarning


def _showwarning(message, category, filename, lineno, file=None, line=None):
    if file is None:
        err_write(warnings.formatwarning(message, category, filename, lineno, line))
    else:
        _orig_showwarning(message, category, filename, lineno, file=file, line=line)


warnings.showwarning = _showwarning


def die(msg):
    err_write(f"ERROR [ci-local]: {msg}\n")
    sys.exit(1)


dir_flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0)
leaf_flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | getattr(os, "O_CLOEXEC", 0)


def read_text_nofollow(parent_fd, rel):
    parts = [p for p in rel.split("/") if p]
    if not parts or any(p in (".", "..") for p in parts):
        die(f"refusing unsafe test path: {rel}")
    cur_fd = parent_fd
    leaf_fd = -1
    try:
        for comp in parts[:-1]:
            try:
                next_fd = os.open(comp, dir_flags, dir_fd=cur_fd)
            except OSError as exc:
                die(f"refusing missing or symlinked directory '{comp}' in {rel}: {exc}")
            if cur_fd != parent_fd:
                os.close(cur_fd)
            cur_fd = next_fd
        try:
            leaf_fd = os.open(parts[-1], leaf_flags, dir_fd=cur_fd)
        except OSError as exc:
            die(f"refusing missing or symlinked file {rel}: {exc}")
        st = os.fstat(leaf_fd)
        if not stat.S_ISREG(st.st_mode):
            die(f"refusing non-regular file {rel}")
        with os.fdopen(leaf_fd, "rb", closefd=True) as f:
            leaf_fd = -1
            return f.read().decode("utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        die(f"failed to read UTF-8 file {rel}: {exc}")
    finally:
        if leaf_fd >= 0:
            os.close(leaf_fd)
        if cur_fd != parent_fd:
            os.close(cur_fd)


def strip_rust_comments(src):
    out = []
    i = 0
    n = len(src)
    block_depth = 0
    in_str = False
    while i < n:
        ch = src[i]
        nxt = src[i + 1] if i + 1 < n else ""
        if block_depth > 0:
            if ch == "/" and nxt == "*":
                block_depth += 1
                i += 2
            elif ch == "*" and nxt == "/":
                block_depth -= 1
                i += 2
            else:
                if ch == "\n":
                    out.append("\n")
                i += 1
        elif in_str:
            out.append(ch)
            if ch == "\\" and i + 1 < n:
                out.append(src[i + 1])
                i += 2
            else:
                if ch == '"':
                    in_str = False
                i += 1
        elif ch == "/" and nxt == "/":
            i += 2
            while i < n and src[i] != "\n":
                i += 1
        elif ch == "/" and nxt == "*":
            block_depth = 1
            i += 2
        else:
            if ch == '"':
                in_str = True
            out.append(ch)
            i += 1
    return "".join(out)


mod_re = re.compile(
    r'(?:#\s*\[\s*path\s*=\s*"([^"]+)"\s*\]\s*)?(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;'
)

repo_dir = sys.argv[1]
orphans = []
root_fd = -1
try:
    try:
        root_fd = os.open(repo_dir, dir_flags)
    except OSError as exc:
        die(f"failed to open repository root: {exc}")
    crates_fd = -1
    try:
        try:
            crates_fd = os.open("crates", dir_flags, dir_fd=root_fd)
        except OSError as exc:
            die(f"refusing symlinked or inaccessible crates directory: {exc}")
        crate_names = []
        try:
            with os.scandir(crates_fd) as it:
                for entry in it:
                    st = os.lstat(entry.name, dir_fd=crates_fd)
                    if stat.S_ISDIR(st.st_mode):
                        crate_names.append(entry.name)
        except OSError as exc:
            die(f"failed to scan crates directory: {exc}")
        crate_names.sort()

        for cname in crate_names:
            crate_fd = -1
            try:
                try:
                    crate_fd = os.open(cname, dir_flags, dir_fd=crates_fd)
                except OSError as exc:
                    die(f"refusing symlinked or inaccessible crate directory crates/{cname}: {exc}")
                try:
                    os.lstat("Cargo.toml", dir_fd=crate_fd)
                except FileNotFoundError:
                    continue
                except OSError as exc:
                    die(f"failed to stat crates/{cname}/Cargo.toml: {exc}")
                try:
                    manifest = tomllib.loads(read_text_nofollow(crate_fd, "Cargo.toml"))
                except tomllib.TOMLDecodeError as exc:
                    die(f"invalid TOML in crates/{cname}/Cargo.toml: {exc}")
                if manifest.get("package", {}).get("autotests") is not False:
                    continue
                try:
                    st_tests = os.lstat("tests", dir_fd=crate_fd)
                except FileNotFoundError:
                    continue
                except OSError as exc:
                    die(f"failed to stat crates/{cname}/tests: {exc}")
                if not stat.S_ISDIR(st_tests.st_mode):
                    die(f"crates/{cname}/tests is not a real directory")

                # Collect only Cargo's auto-discovered test entrypoints: tests/*.rs and tests/*/main.rs.
                entrypoints = []
                tests_fd = -1
                try:
                    try:
                        tests_fd = os.open("tests", dir_flags, dir_fd=crate_fd)
                    except OSError as exc:
                        die(f"failed to open crates/{cname}/tests: {exc}")
                    sub_dirs = []
                    try:
                        with os.scandir(tests_fd) as tit:
                            for te in tit:
                                tst = os.lstat(te.name, dir_fd=tests_fd)
                                if stat.S_ISREG(tst.st_mode) and te.name.endswith(".rs"):
                                    entrypoints.append(f"tests/{te.name}")
                                elif stat.S_ISDIR(tst.st_mode):
                                    sub_dirs.append(te.name)
                    except OSError as exc:
                        die(f"failed to scan crates/{cname}/tests: {exc}")
                    for sub in sub_dirs:
                        sub_fd = -1
                        try:
                            try:
                                sub_fd = os.open(sub, dir_flags, dir_fd=tests_fd)
                            except OSError as exc:
                                die(f"failed to open crates/{cname}/tests/{sub}: {exc}")
                            try:
                                mst = os.lstat("main.rs", dir_fd=sub_fd)
                                if stat.S_ISREG(mst.st_mode):
                                    entrypoints.append(f"tests/{sub}/main.rs")
                            except FileNotFoundError:
                                pass
                            except OSError as exc:
                                die(f"failed to stat crates/{cname}/tests/{sub}/main.rs: {exc}")
                        finally:
                            if sub_fd >= 0:
                                os.close(sub_fd)
                finally:
                    if tests_fd >= 0:
                        os.close(tests_fd)

                covered = set()
                for target in manifest.get("test", []):
                    tpath = target.get("path")
                    if not tpath and "name" in target:
                        tpath = f"tests/{target['name']}.rs"
                    if not tpath:
                        continue
                    norm_t = posixpath.normpath(tpath)
                    covered.add(norm_t)
                    if norm_t.startswith("tests/"):
                        src = strip_rust_comments(read_text_nofollow(crate_fd, norm_t))
                        base_dir = posixpath.dirname(norm_t)
                        for m in mod_re.finditer(src):
                            attr_path, mod_name = m.group(1), m.group(2)
                            if attr_path:
                                covered.add(posixpath.normpath(posixpath.join(base_dir, attr_path)))
                            else:
                                covered.add(posixpath.normpath(posixpath.join(base_dir, f"{mod_name}.rs")))
                                covered.add(posixpath.normpath(posixpath.join(base_dir, mod_name, "main.rs")))

                for ep in sorted(entrypoints):
                    if ep not in covered:
                        orphans.append(f"crates/{cname}/{ep}")
            finally:
                if crate_fd >= 0:
                    os.close(crate_fd)
    finally:
        if crates_fd >= 0:
            os.close(crates_fd)
finally:
    if root_fd >= 0:
        os.close(root_fd)

if orphans:
    err_write("ERROR [ci-local]: Orphaned integration test entrypoint(s) in autotests=false crate(s):\n")
    for o in orphans:
        err_write(f"  {o}\n")
    sys.exit(1)
PY
    (( _py_rc == 0 )) || return "$_py_rc"
  fi
}
run_stage "shell syntax check (scripts/*.sh, bin/*)" check_shell_syntax

# Stage 2: Formatting check (matches AGENTS.md)
run_stage "cargo fmt --all -- --check" "$CARGO_BIN" fmt --all -- --check

# Stage 3: Strict Clippy on all 12 default workspace crates (vendored eframe/egui-winit
# are compiled as dependencies rather than lint-denied here).
run_stage "cargo clippy (${cargo_lock_args[*]} --all-targets ${clippy_tail[*]:-})" \
  "$CARGO_BIN" clippy ${cargo_lock_args[@]+"${cargo_lock_args[@]}"} --all-targets ${clippy_tail[@]+"${clippy_tail[@]}"}

# Stage 4: Unified default-members test build/link/run (avoids per-package Cargo
# feature-unification duplication while keeping heavy binary linking strictly 1-at-a-time
# inside fleet-ci MemoryMax=3200M).
# Note: External CPU-lavapipe receipt tests in editbay-delivery and editbay-app are
# #[ignore]; run manually under the receipt harness with `-- --ignored --skip hevc_main10`.
run_stage "cargo test compile libs (${cargo_lock_args[*]} --lib --no-run)" \
  "$CARGO_BIN" test ${cargo_lock_args[@]+"${cargo_lock_args[@]}"} --lib --no-run

run_stage "cargo test link targets (${cargo_lock_args[*]} --no-run)" \
  run_heavy_link_cmd "$CARGO_BIN" test ${cargo_lock_args[@]+"${cargo_lock_args[@]}"} --no-run

run_stage "cargo test (${cargo_lock_args[*]} -- --test-threads=$RUST_TEST_THREADS)" \
  "$CARGO_BIN" test ${cargo_lock_args[@]+"${cargo_lock_args[@]}"} -- --test-threads="$RUST_TEST_THREADS"

# Stage 5: Debug workspace build (capped to 1 job unless caller overrode)
run_stage "cargo build (${cargo_lock_args[*]})" \
  run_heavy_link_cmd "$CARGO_BIN" build ${cargo_lock_args[@]+"${cargo_lock_args[@]}"}

# Stage 6: Offline R2 CI regression suite
run_ci_local_tests() {
  [[ -f scripts/test-ci-local.sh && ! -L scripts/test-ci-local.sh ]] \
    || die "scripts/test-ci-local.sh missing or symlink"
  TMPDIR="$CI_WORK/tmp" TMP="$CI_WORK/tmp" TEMP="$CI_WORK/tmp" \
    "$BASH_BIN" -- scripts/test-ci-local.sh
}
if (( SKIP_GITLEAKS == 1 )) && ! resolve_gitleaks >/dev/null; then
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
