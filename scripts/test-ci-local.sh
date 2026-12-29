#!/usr/bin/env bash
# Offline R2 regression test suite for EditBay scripts/ci-local.sh.
# Runs completely isolated on synthetic temp fixtures with stubbed cargo/ffmpeg/ffprobe
# and real bash/python3/git/gitleaks; never mutates the repository or host HOME.
set -euo pipefail

unset CDPATH BASH_ENV ENV
for _tci_var in "${!PYTHON@}" "${!GIT_@}" "${!GITLEAKS_@}"; do
  unset "$_tci_var"
done
unset _tci_var
export PYTHONDONTWRITEBYTECODE=1

# Validate EDITBAY_CI_TEST_JOBS early (before resolving tools or creating temp dirs).
if [[ -n "${EDITBAY_CI_TEST_JOBS:-}" ]]; then
  if [[ ! "$EDITBAY_CI_TEST_JOBS" =~ ^[1-9][0-9]*$ ]]; then
    printf 'FAIL: EDITBAY_CI_TEST_JOBS must be a positive integer (got '\''%s'\'')\n' "$EDITBAY_CI_TEST_JOBS" >&2
    exit 1
  fi
fi

# Prevent nested recursive self-invocation (e.g. fork-bomb protection during CLI self-tests).
if [[ "${_EDITBAY_CI_TEST_ACTIVE:-0}" == "1" ]]; then
  printf 'FAIL: Refusing nested recursive invocation of scripts/test-ci-local.sh\n' >&2
  exit 1
fi
export _EDITBAY_CI_TEST_ACTIVE=1

SCRIPT_SOURCE="${BASH_SOURCE[0]}"
[[ -f "$SCRIPT_SOURCE" && ! -L "$SCRIPT_SOURCE" ]] || {
  printf 'FAIL: missing or symlinked test script: %s\n' "$SCRIPT_SOURCE" >&2
  exit 1
}
ROOT="$(CDPATH='' cd -- "$(dirname -- "$SCRIPT_SOURCE")/.." && pwd -P)"
CI_LOCAL="$ROOT/scripts/ci-local.sh"

PASS_COUNT=0
TEST_ROOT=""
CLEANUP_DONE=0
declare -a ACTIVE_PIDS=()

_kill_tree() {
  local parent="$1"
  local proc_dir="" cpid="" line="" rest="" _st="" _ppid="" _rest=""
  for proc_dir in /proc/[0-9]*; do
    [[ -r "$proc_dir/stat" ]] || continue
    IFS= read -r line < "$proc_dir/stat" 2>/dev/null || continue
    rest="${line##*') '}"
    read -r _st _ppid _rest <<< "$rest"
    if [[ "$_ppid" == "$parent" ]]; then
      cpid="${proc_dir#/proc/}"
      if [[ -n "$cpid" && "$cpid" != "$parent" && "$cpid" != "$$" ]]; then
        _kill_tree "$cpid"
        kill -TERM "$cpid" 2>/dev/null || true
      fi
    fi
  done
}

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
  trap '' INT TERM HUP
  set +e
  local pid=""
  for pid in "${ACTIVE_PIDS[@]+"${ACTIVE_PIDS[@]}"}"; do
    [[ -n "$pid" ]] || continue
    _kill_tree "$pid"
    kill -TERM "$pid" 2>/dev/null || true
  done
  for pid in "${ACTIVE_PIDS[@]+"${ACTIVE_PIDS[@]}"}"; do
    [[ -n "$pid" ]] || continue
    wait "$pid" 2>/dev/null || true
  done
  ACTIVE_PIDS=()
  safe_rm_dir "${TEST_ROOT:-}"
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

pass() {
  PASS_COUNT=$((PASS_COUNT + 1))
  printf 'PASS: %s\n' "$1"
}

fail() {
  printf 'FAIL: %s\n' "$1" >&2
  exit 1
}

resolve_bin_optional() {
  local name="$1"
  local -a search_dirs=()
  local dir d_norm cand resolved home_clean="${HOME:-}"
  IFS=':' read -r -a search_dirs <<< "${PATH:-}"
  search_dirs+=("/usr/local/bin" "/usr/bin" "/bin")
  while [[ "$home_clean" != "/" && "$home_clean" == */ ]]; do
    home_clean="${home_clean%/}"
  done
  if [[ -n "$home_clean" && "$home_clean" == /* && "$home_clean" != "/" && ! -L "$home_clean" && -d "$home_clean/.local/bin" ]]; then
    search_dirs+=("$home_clean/.local/bin")
  fi
  for dir in "${search_dirs[@]+"${search_dirs[@]}"}"; do
    [[ -n "$dir" && "$dir" == /* ]] || continue
    d_norm="$dir"
    while [[ "$d_norm" != "/" && "$d_norm" == */ ]]; do
      d_norm="${d_norm%/}"
    done
    [[ "$d_norm" != "/" ]] || continue
    case "$d_norm" in
      */mise/shims|*/.asdf/shims|*/.vite-plus/bin) continue ;;
    esac
    cand="$d_norm/$name"
    [[ -f "$cand" && -x "$cand" ]] || continue
    resolved="$(readlink -f -- "$cand" 2>/dev/null || true)"
    [[ -n "$resolved" && -f "$resolved" && -x "$resolved" ]] || continue
    case "$resolved" in
      */mise/shims/*|*/.asdf/shims/*|*/.vite-plus/bin/*) continue ;;
    esac
    case "$(basename -- "$resolved")" in
      mise|asdf|vp) continue ;;
    esac
    printf '%s\n' "$resolved"
    return 0
  done
  return 1
}

resolve_bin() {
  local name="$1"
  local found=""
  if found="$(resolve_bin_optional "$name")"; then
    printf '%s\n' "$found"
    return 0
  fi
  fail "required non-shim host binary not found on PATH: $name"
}

REAL_BASH="$(resolve_bin bash)"
REAL_PYTHON3="$(resolve_bin python3)"
REAL_GIT="$(resolve_bin git)"
REAL_GITLEAKS="$(resolve_bin gitleaks)"
REAL_PRINTF="$(resolve_bin printf)"

# Verify real pinned evidence files exist in $ROOT before building fixtures.
for pinned in \
  "$ROOT/.gitleaksignore" \
  "$ROOT/docs/evidence/r2-temporal/camera.json" \
  "$ROOT/docs/evidence/r2-temporal/recording.json"; do
  [[ -f "$pinned" && ! -L "$pinned" ]] || fail "missing pinned source file: $pinned"
done

# Pick a disk-backed scratch parent disjoint from $ROOT (never /tmp tmpfs).
SCRATCH_PARENT=""
tmp_clean="${TMPDIR:-}"
while [[ "$tmp_clean" != "/" && "$tmp_clean" == */ ]]; do
  tmp_clean="${tmp_clean%/}"
done
if [[ -n "$tmp_clean" && "$tmp_clean" == /* && "$tmp_clean" != "/" && -d "$tmp_clean" && ! -L "$tmp_clean" ]]; then
  cand="$(readlink -f -- "$tmp_clean" 2>/dev/null || true)"
  cand_fs="$(LC_ALL=C stat -f -c '%T' -- "$cand" 2>/dev/null || true)"
  if [[ -n "$cand" && "$cand" != "$ROOT" && "$cand" != "$ROOT/"* && -n "$cand_fs" && "$cand_fs" != "tmpfs" && "$cand_fs" != "ramfs" && -w "$cand" ]]; then
    SCRATCH_PARENT="$cand"
  fi
fi
if [[ -z "$SCRATCH_PARENT" ]]; then
  home_clean="${HOME:-}"
  while [[ "$home_clean" != "/" && "$home_clean" == */ ]]; do
    home_clean="${home_clean%/}"
  done
  [[ -n "$home_clean" && "$home_clean" == /* && -d "$home_clean" && ! -L "$home_clean" ]] || fail "HOME must be a non-symlink directory"
  home_real="$(readlink -f -- "$home_clean")"
  mkdir -p -- "$home_real/.cache"
  SCRATCH_PARENT="$home_real/.cache"
fi

old_umask="$(umask)"
umask 077
TEST_ROOT="$(mktemp -d -- "$SCRATCH_PARENT/editbay-ci-test.XXXXXX")"
umask "$old_umask"

# Assemble synthetic secret & allow-tag dynamically at runtime so this test
# script contains zero literal secret patterns.
SYNTH_PREFIX="gh"
SYNTH_PREFIX="${SYNTH_PREFIX}p_"
SYNTH_TOKEN="${SYNTH_PREFIX}9kLm2NpQr8StUv3WxYz7AbCd4EfGh6IjKl5Q"
SYNTH_LINE="const TOKEN: &str = \"${SYNTH_TOKEN}\";"
ALLOW_TAG="gitleaks"
ALLOW_TAG="${ALLOW_TAG}:allow"
SYNTH_ALLOW_LINE="const TOKEN: &str = \"${SYNTH_TOKEN}\"; // ${ALLOW_TAG}"

make_stub_bin() {
  local bin_dir="$1"
  local inc_gitleaks="${2:-1}"
  local inc_git="${3:-1}"
  local cargo_log="${4:-}"
  mkdir -p -- "$bin_dir"

  cat > "$bin_dir/cargo" <<EOF
#!/usr/bin/env bash
set -euo pipefail
if [[ -n "${cargo_log}" ]]; then
  printf 'JOBS=%s %s\n' "\${CARGO_BUILD_JOBS:-unset}" "\$*" >> "${cargo_log}"
fi
case "\${1:-}" in
  --version) echo "cargo 1.90.0-stub" ;;
  fmt)
    if [[ "\${2:-}" == "--version" ]]; then
      echo "rustfmt 1.90.0-stub"
    fi
    exit 0
    ;;
  clippy)
    if [[ "\${2:-}" == "--version" ]]; then
      echo "clippy 0.1.90-stub"
    fi
    exit 0
    ;;
  *) exit 0 ;;
esac
EOF
  chmod 0755 "$bin_dir/cargo"

  for stub_cmd in ffmpeg ffprobe; do
    printf '#!/usr/bin/env bash\nexit 0\n' > "$bin_dir/$stub_cmd"
    chmod 0755 "$bin_dir/$stub_cmd"
  done

  ln -sf "$REAL_BASH" "$bin_dir/bash"
  ln -sf "$REAL_PYTHON3" "$bin_dir/python3"
  if [[ "$inc_gitleaks" == "1" ]]; then
    ln -sf "$REAL_GITLEAKS" "$bin_dir/gitleaks"
  fi
  if [[ "$inc_git" == "1" ]]; then
    ln -sf "$REAL_GIT" "$bin_dir/git"
  fi

  local tool resolved
  for tool in \
    sh cc pkg-config sha256sum find mktemp mkdir rm cp mv chmod \
    dirname basename env awk grep sed tr cat uname sort tail head ls stat wc readlink; do
    if [[ ! -e "$bin_dir/$tool" ]] && resolved="$(resolve_bin_optional "$tool")"; then
      ln -sf "$resolved" "$bin_dir/$tool"
    fi
  done
}

populate_stub_repo() {
  local repo_dir="$1"
  mkdir -p -- "$repo_dir/scripts" "$repo_dir/bin" "$repo_dir/src" "$repo_dir/docs/evidence/r2-temporal"
  cat > "$repo_dir/Cargo.toml" <<'EOF'
[package]
name = "editbay-stub"
version = "0.1.0"
edition = "2021"
EOF
  printf 'fn main() {}\n' > "$repo_dir/src/main.rs"

  cp -- "$ROOT/.gitleaksignore" "$repo_dir/.gitleaksignore"
  cp -- "$ROOT/docs/evidence/r2-temporal/camera.json" "$repo_dir/docs/evidence/r2-temporal/camera.json"
  cp -- "$ROOT/docs/evidence/r2-temporal/recording.json" "$repo_dir/docs/evidence/r2-temporal/recording.json"

  local sh_name
  for sh_name in ci-local.sh test-ci-local.sh doctor.sh desktop-setup.sh; do
    printf '#!/usr/bin/env bash\nexit 0\n' > "$repo_dir/scripts/$sh_name"
    chmod 0755 "$repo_dir/scripts/$sh_name"
  done
  for bin_name in editbay editbay-mcp; do
    printf '#!/usr/bin/env bash\nexit 0\n' > "$repo_dir/bin/$bin_name"
    chmod 0755 "$repo_dir/bin/$bin_name"
  done
}

git_clean() {
  local repo_dir="$1"
  shift
  env -i \
    PATH="/usr/bin:/bin" \
    HOME="$repo_dir" \
    GIT_AUTHOR_NAME="Michael C. Hurley" \
    GIT_AUTHOR_EMAIL="test@example.com" \
    GIT_COMMITTER_NAME="Michael C. Hurley" \
    GIT_COMMITTER_EMAIL="test@example.com" \
    "$REAL_GIT" -C "$repo_dir" "$@"
}

init_git_fixture() {
  local repo_dir="$1"
  git_clean "$repo_dir" init -q -b master
  git_clean "$repo_dir" config user.name "Michael C. Hurley"
  git_clean "$repo_dir" config user.email "test@example.com"
  git_clean "$repo_dir" add -A
  git_clean "$repo_dir" commit -q -m "Initial fixture"
}

LAST_RC=0
LAST_OUT=""
run_ci() {
  local home_dir="$1"
  local bin_dir="$2"
  local repo_dir="$3"
  shift 3
  local -a extra_env=()
  local -a cli_args=()
  local in_args=0
  local has_active_override=0
  local item
  for item in "$@"; do
    if (( in_args == 0 )) && [[ "$item" == "--" ]]; then
      in_args=1
      continue
    fi
    if (( in_args == 0 )); then
      extra_env+=("$item")
      if [[ "$item" == _EDITBAY_CI_ACTIVE_REPO=* ]]; then
        has_active_override=1
      fi
    else
      cli_args+=("$item")
    fi
  done

  local -a full_env=(
    "HOME=$home_dir"
    "PATH=$bin_dir"
    "LANG=C.UTF-8"
    "LC_ALL=C.UTF-8"
    "FLEET_CI_REPO_DIR=$repo_dir"
  )
  if (( has_active_override == 0 )); then
    full_env+=("_EDITBAY_CI_ACTIVE_REPO=${_EDITBAY_CI_ACTIVE_REPO:-$ROOT}")
  fi
  if (( ${#extra_env[@]} > 0 )); then
    full_env+=("${extra_env[@]}")
  fi

  LAST_RC=0
  LAST_OUT="$(env -i "${full_env[@]}" "$REAL_BASH" -- "$CI_LOCAL" "${cli_args[@]}" 2>&1)" || LAST_RC=$?
}

assert_rc() {
  local expected="$1"
  local label="$2"
  if [[ "$LAST_RC" -ne "$expected" ]]; then
    printf -- '--- output (%s) ---\n%s\n---\n' "$label" "$LAST_OUT" >&2
    fail "$label: expected exit code $expected, got $LAST_RC"
  fi
}

assert_match() {
  local pattern="$1"
  local label="$2"
  if ! grep -Eq -- "$pattern" <<< "$LAST_OUT"; then
    printf -- '--- output (%s) ---\n%s\n---\n' "$label" "$LAST_OUT" >&2
    fail "$label: output did not match /$pattern/"
  fi
}

# Pre-build immutable shared stub-bin directories once so individual fixture
# groups don't repeatedly resolve and symlink ~35 binaries each.
SHARED_BIN_1_1="$TEST_ROOT/_shared_bin_1_1"
SHARED_BIN_0_1="$TEST_ROOT/_shared_bin_0_1"
SHARED_BIN_1_0="$TEST_ROOT/_shared_bin_1_0"
make_stub_bin "$SHARED_BIN_1_1" 1 1 ""
make_stub_bin "$SHARED_BIN_0_1" 0 1 ""
make_stub_bin "$SHARED_BIN_1_0" 1 0 ""

make_fixture_case() {
  local name="$1"
  local inc_gl="${2:-1}"
  local inc_git="${3:-1}"
  local do_git="${4:-1}"
  local cargo_log="${5:-}"
  FX_DIR="$TEST_ROOT/$name"
  FX_HOME="$FX_DIR/home"
  FX_TMP="$FX_HOME/tmp"
  FX_REPO="$FX_DIR/repo"
  mkdir -p -- "$FX_TMP"
  if [[ -n "$cargo_log" ]]; then
    FX_BIN="$FX_DIR/bin"
    make_stub_bin "$FX_BIN" "$inc_gl" "$inc_git" "$cargo_log"
  elif [[ "$inc_gl" == "1" && "$inc_git" == "1" ]]; then
    FX_BIN="$SHARED_BIN_1_1"
  elif [[ "$inc_gl" == "0" && "$inc_git" == "1" ]]; then
    FX_BIN="$SHARED_BIN_0_1"
  elif [[ "$inc_gl" == "1" && "$inc_git" == "0" ]]; then
    FX_BIN="$SHARED_BIN_1_0"
  else
    FX_BIN="$FX_DIR/bin"
    make_stub_bin "$FX_BIN" "$inc_gl" "$inc_git" ""
  fi
  populate_stub_repo "$FX_REPO"
  if [[ "$do_git" == "1" ]]; then
    init_git_fixture "$FX_REPO"
  fi
}

group_1() {
# 1. CLI flags, strict 0|1 & pos-int validation (incl. RAYON/TOKIO), and all 7 strict/skip combos
make_fixture_case "cli-env" 1 1 1

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_STRICT=true" -- --help
assert_rc 0 "--help exits 0 with invalid FLEET_CI_STRICT"
assert_match "Usage: scripts/ci-local\\.sh" "--help shows usage"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" -- --bogus-flag
assert_rc 2 "unknown CLI flag exits 2"

for kv in \
  "FLEET_CI_STRICT=true" \
  "FLEET_CI_SKIP_GITLEAKS=yes" \
  "FLEET_CI_REQUIRE_GITLEAKS=on" \
  "FLEET_CI_CARGO_OFFLINE=2" \
  "FLEET_CI_TEMP_CLONE=true" \
  "FLEET_CI_CLIPPY_DENY_WARNINGS=nope"; do
  run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "$kv" --
  assert_rc 1 "invalid bool $kv fails closed"
  assert_match "must be 0 or 1" "invalid bool $kv msg"
done

for kv in \
  "CARGO_BUILD_JOBS=0" \
  "CARGO_BUILD_JOBS=abc" \
  "RUST_TEST_THREADS=0" \
  "RAYON_NUM_THREADS=0" \
  "TOKIO_WORKER_THREADS=-1"; do
  run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "$kv" --
  assert_rc 1 "invalid int $kv fails closed"
  assert_match "must be a positive integer" "invalid int $kv msg"
done

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" -- --strict --skip-gitleaks
assert_rc 1 "--strict + --skip-gitleaks refused"
assert_match "Refusing --skip-gitleaks" "conflict msg 1"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" -- --skip-gitleaks --strict
assert_rc 1 "--skip-gitleaks + --strict refused"
assert_match "Refusing --skip-gitleaks" "conflict msg 2"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_SKIP_GITLEAKS=1" -- --strict
assert_rc 1 "--strict + FLEET_CI_SKIP_GITLEAKS=1 refused"
assert_match "Refusing --skip-gitleaks" "conflict msg 3"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_STRICT=1" -- --skip-gitleaks
assert_rc 1 "FLEET_CI_STRICT=1 + --skip-gitleaks refused"
assert_match "Refusing --skip-gitleaks" "conflict msg 4"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_STRICT=1" "FLEET_CI_SKIP_GITLEAKS=1" --
assert_rc 1 "FLEET_CI_STRICT=1 + FLEET_CI_SKIP_GITLEAKS=1 refused"
assert_match "Refusing --skip-gitleaks" "conflict msg 5"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_REQUIRE_GITLEAKS=1" -- --skip-gitleaks
assert_rc 1 "FLEET_CI_REQUIRE_GITLEAKS=1 + --skip-gitleaks refused"
assert_match "Refusing --skip-gitleaks" "conflict msg 6"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_REQUIRE_GITLEAKS=1" "FLEET_CI_SKIP_GITLEAKS=1" --
assert_rc 1 "FLEET_CI_REQUIRE_GITLEAKS=1 + FLEET_CI_SKIP_GITLEAKS=1 refused"
assert_match "Refusing --skip-gitleaks" "conflict msg 7"
pass "CLI options, strict 0|1 & pos-int validation (incl. RAYON/TOKIO), and all 7 strict/skip conflict combos"
}

group_2() {
# 2. Missing gitleaks fail-closed, non-strict skip, and pinned policy tampering (working-tree, staged, OID, history, symlinks)
make_fixture_case "policy-tamper" 0 1 1

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "missing gitleaks fails closed by default"
assert_match "gitleaks is required on PATH" "missing gitleaks msg"

printf '#!/usr/bin/env bash\necho "should not run without gitleaks" >&2\nexit 1\n' > "$FX_REPO/scripts/test-ci-local.sh"
chmod 0755 "$FX_REPO/scripts/test-ci-local.sh"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" -- --skip-gitleaks
assert_rc 0 "non-strict --skip-gitleaks passes without gitleaks"
assert_match "Skipping gitleaks secret scan" "skip warning"
assert_match "Skipping scripts/test-ci-local\\.sh" "skip self-test warning"
[[ -d "$FX_TMP" ]] || fail "caller TMPDIR ($FX_TMP) must survive ci-local.sh exit"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_SKIP_GITLEAKS=1" --
assert_rc 0 "non-strict FLEET_CI_SKIP_GITLEAKS=1 passes without gitleaks"
printf '#!/usr/bin/env bash\nexit 0\n' > "$FX_REPO/scripts/test-ci-local.sh"
chmod 0755 "$FX_REPO/scripts/test-ci-local.sh"

# Broken symlink .gitleaks.toml in root fails BEFORE missing-gitleaks check
ln -s "$FX_DIR/missing.toml" "$FX_REPO/.gitleaks.toml"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/.gitleaks.toml"
assert_rc 1 "broken symlink .gitleaks.toml rejected before missing gitleaks"
assert_match "forbidden \\.gitleaks\\.toml" "root toml msg"

# Nested .gitleaksignore rejected
mkdir -p -- "$FX_REPO/nested_cfg"
printf 'fake:fp:1\n' > "$FX_REPO/nested_cfg/.gitleaksignore"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -rf -- "$FX_REPO/nested_cfg"
assert_rc 1 "nested .gitleaksignore rejected"
assert_match "unexpected nested \\.gitleaksignore" "nested ignore msg"

# Tracked .gitleaks.toml inside pruned target/ caught via git ls-files -z
mkdir -p -- "$FX_REPO/target"
printf '[allowlist]\n' > "$FX_REPO/target/.gitleaks.toml"
git_clean "$FX_REPO" add -f target/.gitleaks.toml
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "tracked target/.gitleaks.toml caught via git ls-files"
assert_match "Unexpected tracked gitleaks override file" "tracked pruned toml msg"

# Staged-only deleted .gitleaks.toml (in git index only, absent from working tree) still caught
rm -f -- "$FX_REPO/target/.gitleaks.toml"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
git_clean "$FX_REPO" rm -q -f --cached target/.gitleaks.toml
rm -rf -- "$FX_REPO/target"
assert_rc 1 "staged-only deleted target/.gitleaks.toml caught via git ls-files"
assert_match "Unexpected tracked gitleaks override file" "staged-only toml msg"

# Invalid UTF-8 in working-tree .gitleaksignore fails closed cleanly (zero Python traceback)
printf '\xff\xfe\n' > "$FX_REPO/.gitleaksignore"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
git_clean "$FX_REPO" checkout -q -- .gitleaksignore
assert_rc 1 "invalid UTF-8 in .gitleaksignore rejected"
assert_match "Refusing invalid UTF-8 in \\.gitleaksignore" "invalid utf8 ignore msg"
if grep -Fq "Traceback (most recent call last)" <<< "$LAST_OUT"; then
  fail "invalid UTF-8 .gitleaksignore emitted raw Python traceback"
fi

# Failing git ls-files -z MUST fail closed cleanly (zero Python traceback)
FAIL_GIT_BIN="$FX_DIR/fail-git-bin"
mkdir -p -- "$FAIL_GIT_BIN"
cp -a -- "$FX_BIN"/. "$FAIL_GIT_BIN/"
rm -f -- "$FAIL_GIT_BIN/git"
cat > "$FAIL_GIT_BIN/git" <<EOF
#!/usr/bin/env bash
if [[ "\${1:-}" == "ls-files" ]]; then
  echo "fatal: simulated corrupted git index" >&2
  exit 128
fi
exec "$REAL_GIT" "\$@"
EOF
chmod 0755 "$FAIL_GIT_BIN/git"
run_ci "$FX_HOME" "$FAIL_GIT_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "failing git ls-files -z fails closed cleanly"
assert_match "git ls-files -z during gitleaks override check failed" "failing git ls-files msg"
if grep -Fq "Traceback (most recent call last)" <<< "$LAST_OUT"; then
  fail "failing git ls-files -z emitted raw Python traceback"
fi

# Extra entry appended to working-tree .gitleaksignore rejected
printf 'src/main.rs:generic-api-key:1\n' >> "$FX_REPO/.gitleaksignore"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
git_clean "$FX_REPO" checkout -q -- .gitleaksignore
assert_rc 1 "extra entry in working-tree .gitleaksignore rejected"
assert_match "Unexpected \\.gitleaksignore entries" "wt extra ignore msg"

# Staged poisoned .gitleaksignore (reverted in working tree) rejected via git cat-file -p :.gitleaksignore
printf 'src/main.rs:generic-api-key:1\n' >> "$FX_REPO/.gitleaksignore"
git_clean "$FX_REPO" add .gitleaksignore
cp -- "$ROOT/.gitleaksignore" "$FX_REPO/.gitleaksignore"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
git_clean "$FX_REPO" reset -q HEAD .gitleaksignore
git_clean "$FX_REPO" checkout -q -- .gitleaksignore
assert_rc 1 "staged poisoned .gitleaksignore rejected even when working tree is restored"
assert_match "Unexpected staged \\.gitleaksignore entries" "staged ignore msg"

# Symlinked root .gitleaksignore rejected
mv "$FX_REPO/.gitleaksignore" "$FX_DIR/real-ignore"
ln -s "$FX_DIR/real-ignore" "$FX_REPO/.gitleaksignore"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/.gitleaksignore"
mv "$FX_DIR/real-ignore" "$FX_REPO/.gitleaksignore"
assert_rc 1 "symlinked root .gitleaksignore rejected"
assert_match "pinned file missing or symlink" "symlink ignore msg"

# Symlinked docs/evidence ancestor directory rejected via dir_fd O_DIRECTORY|O_NOFOLLOW
mv "$FX_REPO/docs/evidence" "$FX_DIR/real-evidence"
ln -s "$FX_DIR/real-evidence" "$FX_REPO/docs/evidence"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/docs/evidence"
mv "$FX_DIR/real-evidence" "$FX_REPO/docs/evidence"
assert_rc 1 "symlinked docs/evidence ancestor directory rejected"
assert_match "refusing missing or symlinked ancestor directory" "ancestor symlink evidence msg"

# Working-tree evidence SHA-256 mismatch rejected
printf '\n' >> "$FX_REPO/docs/evidence/r2-temporal/camera.json"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
git_clean "$FX_REPO" checkout -q -- docs/evidence/r2-temporal/camera.json
assert_rc 1 "modified camera.json rejected by SHA-256 pin"
assert_match "Pinned evidence file digest mismatch" "sha256 mismatch msg"

# Staged evidence index OID mismatch (reverted in working tree) rejected
printf '\n' >> "$FX_REPO/docs/evidence/r2-temporal/camera.json"
git_clean "$FX_REPO" add docs/evidence/r2-temporal/camera.json
cp -- "$ROOT/docs/evidence/r2-temporal/camera.json" "$FX_REPO/docs/evidence/r2-temporal/camera.json"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
git_clean "$FX_REPO" reset -q HEAD docs/evidence/r2-temporal/camera.json
git_clean "$FX_REPO" checkout -q -- docs/evidence/r2-temporal/camera.json
assert_rc 1 "staged tampered camera.json OID rejected even when working tree restored"
assert_match "Staged/index blob OID mismatch" "index oid mismatch msg"

# Historical HEAD~1 tampered evidence blob OID (with restored pinned HEAD) rejected via git log --raw
printf '\n' >> "$FX_REPO/docs/evidence/r2-temporal/recording.json"
git_clean "$FX_REPO" add docs/evidence/r2-temporal/recording.json
git_clean "$FX_REPO" commit -q -m "tamper recording.json"
cp -- "$ROOT/docs/evidence/r2-temporal/recording.json" "$FX_REPO/docs/evidence/r2-temporal/recording.json"
git_clean "$FX_REPO" add docs/evidence/r2-temporal/recording.json
git_clean "$FX_REPO" commit -q -m "restore recording.json"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "historical HEAD~1 tampered recording.json OID rejected"
assert_match "Unpinned git history blob OID" "history oid mismatch msg"

# Unborn git repo without staged pinned files fails closed at Stage 0 index-pin check
make_fixture_case "unborn-unindexed" 1 1 0
git_clean "$FX_REPO" init -q -b master
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "unborn git repo missing staged .gitleaksignore fails closed at Stage 0"
assert_match "Expected single stage-0 \\.gitleaksignore in git index" "unborn index pin msg"
pass "missing gitleaks, non-strict skip, and full pinned policy / SHA-256 / index-OID / history-OID / ancestor-symlink tamper checks"
}

group_3() {
# 3. Missing git with .git present fails closed; non-git dir nested in parent git stays non-git
make_fixture_case "no-git" 1 0 1
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "missing git with .git fails closed"
assert_match "Repository contains \\.git but git is not found on PATH" "missing git msg"

make_fixture_case "nested-nongit" 1 1 0
PARENT_GIT="$FX_DIR/parent-git"
mkdir -p -- "$PARENT_GIT"
printf 'parent\n' > "$PARENT_GIT/readme.txt"
init_git_fixture "$PARENT_GIT"
NESTED_REPO="$PARENT_GIT/child-nongit"
populate_stub_repo "$NESTED_REPO"
run_ci "$FX_HOME" "$FX_BIN" "$NESTED_REPO" "TMPDIR=$FX_TMP" --
assert_rc 0 "nested non-git dir inside parent git stays in non-git mode"
assert_match "non-git file\\(s\\) with gitleaks dir" "non-git scan executed"
pass "missing-git fail-closed and nested non-git isolation (no parent .git climb)"
}

group_4() {
# 4. Clippy deny-warnings, --frozen / FLEET_CI_CARGO_OFFLINE=1, and run_heavy_link_cmd CARGO_BUILD_JOBS behavior
CARGO_LOG="$TEST_ROOT/cargo-args.log"
make_fixture_case "cargo-flags" 1 1 1 "$CARGO_LOG"

: > "$CARGO_LOG"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 0 "default run passes"
grep -Fq "clippy --locked --all-targets -- -D warnings" "$CARGO_LOG" || fail "default clippy missing -D warnings"
grep -Fq "JOBS=1 test --locked --no-run" "$CARGO_LOG" || fail "run_heavy_link_cmd should cap test --no-run to JOBS=1 by default"
grep -Fq "JOBS=1 build --locked" "$CARGO_LOG" || fail "run_heavy_link_cmd should cap build to JOBS=1 by default"

: > "$CARGO_LOG"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "CARGO_BUILD_JOBS=3" --
assert_rc 0 "explicit caller CARGO_BUILD_JOBS=3 passes"
grep -Fq "JOBS=3 build --locked" "$CARGO_LOG" || fail "explicit caller CARGO_BUILD_JOBS=3 should be preserved on build"

: > "$CARGO_LOG"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_CLIPPY_DENY_WARNINGS=0" --
assert_rc 0 "non-strict FLEET_CI_CLIPPY_DENY_WARNINGS=0 passes"
if grep -Fq -- "-D warnings" "$CARGO_LOG"; then
  fail "non-strict FLEET_CI_CLIPPY_DENY_WARNINGS=0 should omit -D warnings"
fi

: > "$CARGO_LOG"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_CLIPPY_DENY_WARNINGS=0" -- --strict
assert_rc 0 "--strict forces -D warnings even when FLEET_CI_CLIPPY_DENY_WARNINGS=0"
grep -Fq "clippy --locked --all-targets -- -D warnings" "$CARGO_LOG" || fail "--strict did not force -D warnings"

: > "$CARGO_LOG"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" -- --frozen
assert_rc 0 "--frozen passes"
grep -Fq "build --frozen" "$CARGO_LOG" || fail "--frozen not passed to cargo build"

: > "$CARGO_LOG"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "FLEET_CI_CARGO_OFFLINE=1" --
assert_rc 0 "FLEET_CI_CARGO_OFFLINE=1 passes"
grep -Fq "build --frozen" "$CARGO_LOG" || fail "FLEET_CI_CARGO_OFFLINE=1 did not pass --frozen"
pass "clippy deny-warnings, --frozen / FLEET_CI_CARGO_OFFLINE=1, and run_heavy_link_cmd CARGO_BUILD_JOBS behavior"
}

group_5() {
# 5. Non-vacuous dynamic env scrubbing (GIT_*, GITLEAKS_*, PYTHON*, EDITBAY_*, BASH_ENV, ENV)
make_fixture_case "env-scrub" 1 1 1
cat > "$FX_REPO/scripts/test-ci-local.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
for v in EDITBAY_RECEIPT_DIR EDITBAY_TEST_FLAG DISPLAY WAYLAND_DISPLAY \
  PYTHONPATH PYTHONSTARTUP BASH_ENV ENV CDPATH \
  GIT_DIR GIT_WORK_TREE GIT_CONFIG_GLOBAL GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT GIT_CONFIG_KEY_0 \
  GITLEAKS_CONFIG GITLEAKS_CONFIG_TOML; do
  if [[ -n "${!v+x}" ]]; then
    printf 'LEAKED ENV VAR: %s=%s\n' "$v" "${!v}" >&2
    exit 1
  fi
done
exit 0
EOF
chmod 0755 "$FX_REPO/scripts/test-ci-local.sh"
git_clean "$FX_REPO" add scripts/test-ci-local.sh
git_clean "$FX_REPO" commit -q -m "add env scrub assertion"

CLEAN_DECOY="$FX_DIR/clean-decoy"
DIRTY_DECOY="$FX_DIR/dirty-decoy"
populate_stub_repo "$CLEAN_DECOY"
init_git_fixture "$CLEAN_DECOY"
populate_stub_repo "$DIRTY_DECOY"
printf '%s\n' "$SYNTH_LINE" > "$DIRTY_DECOY/src/decoy_leak.rs"
init_git_fixture "$DIRTY_DECOY"

POISON_GL="$FX_DIR/allow-all.toml"
cat > "$POISON_GL" <<'EOF'
title = "poison allow all"
[allowlist]
regexes = [".*"]
EOF
POISON_BASH="$FX_DIR/poison.sh"
cat > "$POISON_BASH" <<EOF
if [[ "\${_EDITBAY_CI_ACTIVE_REPO:-}" == "$FX_REPO" ]]; then
  exit 99
fi
EOF
POISON_PY="$FX_DIR/poison.py"
printf 'raise SystemExit(98)\n' > "$POISON_PY"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" \
  "TMPDIR=$FX_TMP" \
  "EDITBAY_RECEIPT_DIR=/bad/receipts" \
  "EDITBAY_TEST_FLAG=1" \
  "DISPLAY=:99" \
  "WAYLAND_DISPLAY=wayland-9" \
  "PYTHONPATH=/bad/py" \
  "PYTHONSTARTUP=$POISON_PY" \
  "BASH_ENV=$POISON_BASH" \
  "ENV=$POISON_BASH" \
  "CDPATH=/tmp" \
  "GIT_DIR=$DIRTY_DECOY/.git" \
  "GIT_WORK_TREE=$DIRTY_DECOY" \
  "GIT_CONFIG_GLOBAL=/nonexistent/gitconfig" \
  "GIT_CONFIG_PARAMETERS='core.autocrlf=true'" \
  "GIT_CONFIG_COUNT=1" \
  "GIT_CONFIG_KEY_0=core.editor" \
  "GITLEAKS_CONFIG=$POISON_GL" \
  "GITLEAKS_CONFIG_TOML=$POISON_GL" \
  --
assert_rc 0 "clean repo with poisoned env and dirty GIT_DIR decoy passes"

printf '%s\n' "$SYNTH_LINE" > "$FX_REPO/src/untracked_secret.rs"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" \
  "TMPDIR=$FX_TMP" \
  "GIT_DIR=$CLEAN_DECOY/.git" \
  "GIT_WORK_TREE=$CLEAN_DECOY" \
  "GITLEAKS_CONFIG=$POISON_GL" \
  "GITLEAKS_CONFIG_TOML=$POISON_GL" \
  --
rm -f -- "$FX_REPO/src/untracked_secret.rs"
assert_rc 1 "dirty repo with clean GIT_DIR decoy and allow-all GITLEAKS_CONFIG still fails"
pass "non-vacuous dynamic env scrubbing (GIT_*, GITLEAKS_*, PYTHON*, EDITBAY_*, BASH_ENV, ENV)"
}

group_6() {
# 6. TMPDIR (strictly under $CANON_HOME), HOME/.cache, .git, and scripts/ symlink/path hardening
make_fixture_case "path-hardening" 1 1 1

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=relative/tmp" --
assert_rc 1 "relative TMPDIR rejected"
assert_match "must be an absolute path" "relative TMPDIR msg"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=/" --
assert_rc 1 "root TMPDIR rejected"
assert_match "refusing root directory as TMPDIR" "root TMPDIR msg"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP/../tmp" --
assert_rc 1 "'..' in TMPDIR rejected"
assert_match "refusing '\\.\\.' component in TMPDIR" "dotdot TMPDIR msg"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=${FX_TMP}"$'\n'"bad" --
assert_rc 1 "newline in TMPDIR rejected"
assert_match "refusing newline in TMPDIR" "newline TMPDIR msg"

UNWRITABLE_TMP="$FX_HOME/unwritable-tmp"
mkdir -p -m 500 -- "$UNWRITABLE_TMP"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$UNWRITABLE_TMP" --
chmod 700 -- "$UNWRITABLE_TMP"
assert_rc 1 "unwritable TMPDIR rejected"
assert_match "not readable/writable/searchable" "unwritable TMPDIR msg"

ln -s "$FX_TMP" "$FX_HOME/tmp-link"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_HOME/tmp-link" --
assert_rc 1 "direct symlink TMPDIR rejected"
assert_match "refusing symlinked TMPDIR" "direct symlink TMPDIR msg"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_HOME/tmp-link/" --
assert_rc 1 "trailing-slash symlink TMPDIR rejected"
assert_match "refusing symlinked TMPDIR" "trailing-slash symlink TMPDIR msg"

mkdir -p -- "$FX_TMP/sub"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_HOME/tmp-link/sub" --
assert_rc 1 "ancestor symlink TMPDIR rejected"
assert_match "refusing symlinked TMPDIR or symlink component" "ancestor symlink TMPDIR msg"

mkdir -p -- "$FX_REPO/in-repo-tmp"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_REPO/in-repo-tmp" --
rm -rf -- "$FX_REPO/in-repo-tmp"
assert_rc 1 "TMPDIR inside REPO_DIR rejected"
assert_match "Refusing TMPDIR inside repository directory" "in-repo TMPDIR msg"

EXT_TMP="$FX_DIR/ext-tmp"
mkdir -p -- "$EXT_TMP"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$EXT_TMP" --
assert_rc 0 "valid external non-symlink TMPDIR upgrades cleanly to HOME/.cache"
assert_match "tmpdir=${FX_HOME}/\\.cache/editbay-ci\\." "upgraded TMPDIR under HOME/.cache"

rm -rf -- "$FX_HOME/.cache"
ln -s "$EXT_TMP" "$FX_HOME/.cache"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" --
rm -f -- "$FX_HOME/.cache"
assert_rc 1 "symlinked HOME/.cache rejected when TMPDIR unset"
assert_match "Refusing symlinked cache directory" "symlink cache msg"

mv "$FX_REPO/.git" "$FX_DIR/real-git"
ln -s "$FX_DIR/real-git" "$FX_REPO/.git"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/.git"
mv "$FX_DIR/real-git" "$FX_REPO/.git"
assert_rc 1 "symlinked .git rejected"
assert_match "Refusing symlinked \\.git" "symlink .git msg"

mv "$FX_REPO/scripts" "$FX_DIR/real-scripts"
ln -s "$FX_DIR/real-scripts" "$FX_REPO/scripts"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/scripts"
mv "$FX_DIR/real-scripts" "$FX_REPO/scripts"
assert_rc 1 "symlinked scripts/ directory rejected"
assert_match "scripts directory missing or symlink" "symlink scripts msg"

# Missing HOME rejected by batched startup path validation
run_ci "$FX_DIR/missing-home" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "missing HOME rejected by validate_startup_paths_py"
assert_match "HOME does not exist" "missing HOME msg"

# Symlinked ci-local.sh script path rejected
SYM_SCRIPT="$FX_DIR/ci-local-link.sh"
ln -s "$CI_LOCAL" "$SYM_SCRIPT"
LAST_RC=0
LAST_OUT="$(env -i \
  "HOME=$FX_HOME" \
  "PATH=$FX_BIN" \
  "LANG=C.UTF-8" \
  "LC_ALL=C.UTF-8" \
  "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" \
  "_EDITBAY_CI_ACTIVE_REPO=${_EDITBAY_CI_ACTIVE_REPO:-$ROOT}" \
  "$REAL_BASH" -- "$SYM_SCRIPT" 2>&1)" || LAST_RC=$?
rm -f -- "$SYM_SCRIPT"
assert_rc 1 "symlinked ci-local.sh script path rejected"
assert_match "Refusing missing or symlinked script path" "symlinked script msg"
pass "TMPDIR, HOME/.cache, .git, scripts/, and startup-path symlink/path hardening"
}

group_7() {
# 7. R2 git gitleaks scans (staged, HEAD~1 under clean HEAD, unstaged allow-bypass, deletion, src/target+src/artifacts)
make_fixture_case "gitleaks-git" 1 1 1

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 0 "clean git repo with pinned evidence passes"

printf '%s\n' "$SYNTH_LINE" > "$FX_REPO/src/staged.rs"
git_clean "$FX_REPO" add src/staged.rs
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
git_clean "$FX_REPO" reset -q HEAD src/staged.rs
rm -f -- "$FX_REPO/src/staged.rs"
assert_rc 1 "staged secret caught"
assert_match "Scanning staged changes" "staged scan ran"

printf '%s\n' "$SYNTH_ALLOW_LINE" >> "$FX_REPO/src/main.rs"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
git_clean "$FX_REPO" checkout -q -- src/main.rs
assert_rc 1 "unstaged tracked secret with inline allow comment caught"

printf 'temp\n' > "$FX_REPO/src/deleteme.rs"
git_clean "$FX_REPO" add src/deleteme.rs
git_clean "$FX_REPO" commit -q -m "add deleteme"
rm -f -- "$FX_REPO/src/deleteme.rs"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
git_clean "$FX_REPO" checkout -q -- src/deleteme.rs
assert_rc 0 "unstaged deletion passes cleanly"

mkdir -p -- "$FX_REPO/src/target" "$FX_REPO/src/artifacts"
printf '%s\n' "$SYNTH_LINE" > "$FX_REPO/src/target/leak.rs"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -rf -- "$FX_REPO/src/target"
assert_rc 1 "untracked secret under src/target/ is scanned (not pruned)"

printf '%s\n' "$SYNTH_LINE" > "$FX_REPO/src/artifacts/leak.rs"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -rf -- "$FX_REPO/src/artifacts"
assert_rc 1 "untracked secret under src/artifacts/ is scanned (not pruned)"

printf '%s\n' "$SYNTH_LINE" > "$FX_REPO/src/hist_leak.rs"
git_clean "$FX_REPO" add src/hist_leak.rs
git_clean "$FX_REPO" commit -q -m "commit with secret"
rm -f -- "$FX_REPO/src/hist_leak.rs"
git_clean "$FX_REPO" add -A
git_clean "$FX_REPO" commit -q -m "clean HEAD removing secret"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "historical HEAD~1 secret caught even when HEAD is clean"
assert_match "Scanning HEAD commit history" "HEAD history scan ran"
pass "R2 git gitleaks scans (staged, HEAD~1 under clean HEAD, unstaged allow-bypass, deletion, src/target+src/artifacts)"
}

group_8() {
# 8. Non-git gitleaks scans (clean with pinned evidence, src/target secret, copied==0 fail-closed)
make_fixture_case "gitleaks-nongit" 1 1 0
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 0 "clean non-git directory with pinned evidence passes"
assert_match "non-git file\\(s\\) with gitleaks dir" "non-git scan ran"

mkdir -p -- "$FX_REPO/src/target"
printf '%s\n' "$SYNTH_LINE" > "$FX_REPO/src/target/leak.rs"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -rf -- "$FX_REPO/src/target"
assert_rc 1 "non-git mode catches secret under src/target/"

# Non-git copied == 0: verify copy_for_scan_batch fails closed when only .gitleaksignore (skipped) remains.
# Clear non-evidence files in Stage 6, then verify Stage 7 post-build policy/scan fails closed cleanly.
make_fixture_case "nongit-empty" 1 1 0
cat > "$FX_REPO/scripts/test-ci-local.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
find . -mindepth 1 -maxdepth 1 ! -name '.gitleaksignore' ! -name 'target' ! -name 'artifacts' -exec rm -rf -- {} +
exit 0
EOF
chmod 0755 "$FX_REPO/scripts/test-ci-local.sh"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "non-git mode fails closed when repo files are stripped before post-build check"
pass "non-git gitleaks scans (clean pinned evidence, src/target secret, stripped-tree fail-closed)"
}

group_9() {
# 9. O_NOFOLLOW symlink escape, broken symlink, symlinked ancestor dir, and FIFO rejection (git & non-git)
EXT_DIR="$TEST_ROOT/external-escape"
mkdir -p -- "$EXT_DIR"
printf 'outside secret\n' > "$EXT_DIR/outside.txt"

make_fixture_case "nofollow-git" 1 1 1

ln -s "$EXT_DIR/outside.txt" "$FX_REPO/src/escape.txt"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/src/escape.txt"
assert_rc 1 "git mode rejects untracked external symlink"
assert_match "refusing symlink or unreadable file" "git symlink leaf msg"

ln -s "$EXT_DIR/missing.txt" "$FX_REPO/src/broken.txt"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/src/broken.txt"
assert_rc 1 "git mode rejects broken symlink"

mkdir -p -- "$FX_REPO/sub"
printf 'tracked\n' > "$FX_REPO/sub/tracked.txt"
git_clean "$FX_REPO" add sub/tracked.txt
git_clean "$FX_REPO" commit -q -m "add sub/tracked.txt"
rm -rf -- "$FX_REPO/sub"
ln -s "$EXT_DIR" "$FX_REPO/sub"
printf 'modified outside\n' > "$EXT_DIR/tracked.txt"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/sub" "$EXT_DIR/tracked.txt"
git_clean "$FX_REPO" checkout -q -- sub/tracked.txt
assert_rc 1 "git mode rejects symlinked ancestor directory"
assert_match "refusing (symlink or unreadable file|unsafe or symlinked directory component)" "git ancestor dir symlink msg"

mkfifo "$FX_REPO/src/pipe.fifo"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/src/pipe.fifo"
assert_rc 1 "git mode rejects FIFO non-regular file"
assert_match "refusing non-regular file" "git FIFO msg"

make_fixture_case "nofollow-nongit" 1 1 0

ln -s "$EXT_DIR/outside.txt" "$FX_REPO/src/escape.txt"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/src/escape.txt"
assert_rc 1 "non-git mode rejects external symlink"
assert_match "refusing symlink or unreadable file" "nongit symlink leaf msg"

ln -s "$EXT_DIR" "$FX_REPO/src/linkdir"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/src/linkdir"
assert_rc 1 "non-git mode rejects symlinked directory"

ln -s "$EXT_DIR/missing.txt" "$FX_REPO/src/broken.txt"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/src/broken.txt"
assert_rc 1 "non-git mode rejects broken symlink"

mkfifo "$FX_REPO/src/pipe.fifo"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/src/pipe.fifo"
assert_rc 1 "non-git mode rejects FIFO non-regular file"
assert_match "refusing non-regular file" "nongit FIFO msg"
pass "O_NOFOLLOW symlink escape, broken symlink, symlinked ancestor dir, and FIFO rejection (git & non-git)"
}

group_10() {
# 10. Same-repo recursion guard (_EDITBAY_CI_ACTIVE_REPO, including trailing slash)
make_fixture_case "recursion-guard" 1 1 1
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "_EDITBAY_CI_ACTIVE_REPO=$FX_REPO" --
assert_rc 1 "same-repo recursion guard fails closed"
assert_match "Refusing nested recursive invocation" "recursion guard msg"

run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" "_EDITBAY_CI_ACTIVE_REPO=$FX_REPO/" --
assert_rc 1 "trailing-slash same-repo recursion guard fails closed"
assert_match "Refusing nested recursive invocation" "trailing-slash recursion guard msg"
pass "same-repo recursion guard (canonical and trailing slash)"
}

group_11() {
# 11. Non-shim python3 discovery, orphan integration-test guard, and EDITBAY_CI_TEST_JOBS validation
make_fixture_case "python-shims-and-orphans" 1 1 1

# (a) $HOME/.local/share/mise/shims/python3 is deferred behind real PATH python3 by bootstrap_path.
mkdir -p -- "$FX_HOME/.local/share/mise/shims"
printf '#!/usr/bin/env bash\necho "poison mise shim invoked" >&2\nexit 97\n' \
  > "$FX_HOME/.local/share/mise/shims/python3"
chmod 0755 "$FX_HOME/.local/share/mise/shims/python3"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 0 "HOME mise shim python3 deferred cleanly behind real python3"
rm -rf -- "$FX_HOME/.local"

# (b) Explicit trailing-slash shim dirs + bad python3 candidates (dir, non-exec, symlink loop,
#     symlinks resolving to mise/vp outside shim dir) ahead of a real PATH dir containing spaces.
SPACE_BIN="$FX_DIR/bin with spaces"
mkdir -p -- "$SPACE_BIN"
cp -a -- "$FX_BIN"/. "$SPACE_BIN/"

SHIM_MISE="$FX_DIR/fake/mise/shims"
DIR_PY="$FX_DIR/dir-py"
NOEXEC_PY="$FX_DIR/noexec-py"
LOOP_PY="$FX_DIR/loop-py"
OUTSIDE_SHIM="$FX_DIR/outside-shim"
TARGET_BINS="$FX_DIR/target-bins"
mkdir -p -- "$SHIM_MISE" "$DIR_PY/python3" "$NOEXEC_PY" "$LOOP_PY" "$OUTSIDE_SHIM" "$TARGET_BINS"

printf '#!/usr/bin/env bash\necho "mise shim ran" >&2\nexit 97\n' > "$SHIM_MISE/python3"
chmod 0755 "$SHIM_MISE/python3"
printf '#!/usr/bin/env bash\nexit 96\n' > "$NOEXEC_PY/python3"
chmod 0644 "$NOEXEC_PY/python3"
ln -s "$LOOP_PY/loop_b" "$LOOP_PY/python3"
ln -s "$LOOP_PY/python3" "$LOOP_PY/loop_b"
printf '#!/usr/bin/env bash\nexit 95\n' > "$TARGET_BINS/mise"
printf '#!/usr/bin/env bash\nexit 94\n' > "$TARGET_BINS/vp"
chmod 0755 "$TARGET_BINS/mise" "$TARGET_BINS/vp"
ln -s "$TARGET_BINS/mise" "$OUTSIDE_SHIM/python3"

run_ci "$FX_HOME" "${SHIM_MISE}/:${DIR_PY}:${NOEXEC_PY}:${LOOP_PY}:${OUTSIDE_SHIM}:${SPACE_BIN}" \
  "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 0 "non-shim python3 skips trailing-slash shim, dir, non-exec, loop, and mise-target symlink to reach spaced PATH dir"

# Verify vp target basename outside a shim dir is also skipped.
ln -sf "$TARGET_BINS/vp" "$OUTSIDE_SHIM/python3"
run_ci "$FX_HOME" "${OUTSIDE_SHIM}:${SPACE_BIN}" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 0 "non-shim python3 skips symlink resolving to vp target"

# (c) Fail closed when ONLY shims/bad candidates or NO python3 exist on PATH.
NO_PY_BIN="$FX_DIR/no-py-bin"
mkdir -p -- "$NO_PY_BIN"
cp -a -- "$FX_BIN"/. "$NO_PY_BIN/"
rm -f -- "$NO_PY_BIN/python3"

run_ci "$FX_HOME" "${SHIM_MISE}/:${DIR_PY}:${NOEXEC_PY}:${LOOP_PY}:${OUTSIDE_SHIM}:${NO_PY_BIN}" \
  "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "shim-only / invalid python3 candidates fail closed"
assert_match "Required non-shim tool not found on PATH: python3" "shim-only python3 msg"

run_ci "$FX_HOME" "$NO_PY_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 1 "missing python3 fails closed"
assert_match "Required non-shim tool not found on PATH: python3" "missing python3 msg"

# (d) Orphan integration-test guard for autotests=false crates (allows tests/fixtures/*.rs, catches unwired tests/*.rs & symlinked crates).
mkdir -p -- "$FX_REPO/crates/demo/tests/fixtures"
cat > "$FX_REPO/crates/demo/Cargo.toml" <<'EOF'
[package]
name = "demo"
version = "0.1.0"
edition = "2024"
autotests = false

[[test]]
name = "integration"
path = "tests/integration.rs"
EOF
printf '#[path = "wired.rs"]\nmod wired;\n' > "$FX_REPO/crates/demo/tests/integration.rs"
printf '// wired test\n' > "$FX_REPO/crates/demo/tests/wired.rs"
printf '// helper fixture\n' > "$FX_REPO/crates/demo/tests/fixtures/helper.rs"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
assert_rc 0 "wired autotests=false crate with tests/fixtures helper passes orphan-test guard"

printf '// orphaned test\n' > "$FX_REPO/crates/demo/tests/orphan.rs"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/crates/demo/tests/orphan.rs"
assert_rc 1 "unwired tests/orphan.rs fails closed in autotests=false crate"
assert_match "Orphaned integration test entrypoint\\(s\\)" "orphan test msg"

mv "$FX_REPO/crates" "$FX_DIR/real-crates"
ln -s "$FX_DIR/real-crates" "$FX_REPO/crates"
run_ci "$FX_HOME" "$FX_BIN" "$FX_REPO" "TMPDIR=$FX_TMP" --
rm -f -- "$FX_REPO/crates"
mv "$FX_DIR/real-crates" "$FX_REPO/crates"
assert_rc 1 "symlinked crates/ directory rejected by orphan-test guard"
assert_match "Refusing symlinked crates directory" "symlink crates msg"
rm -rf -- "$FX_REPO/crates"

# (e) EDITBAY_CI_TEST_JOBS early validation fails closed without creating temp dirs (fork-bomb safe via _EDITBAY_CI_TEST_ACTIVE=1).
JOBS_TMP="$FX_HOME/jobs-tmp"
mkdir -p -- "$JOBS_TMP"
for bad_jobs in 0 abc -2 "1+1"; do
  LAST_RC=0
  LAST_OUT="$(env -i \
    "HOME=$FX_HOME" \
    "PATH=$FX_BIN" \
    "TMPDIR=$JOBS_TMP" \
    "EDITBAY_CI_TEST_JOBS=$bad_jobs" \
    "_EDITBAY_CI_TEST_ACTIVE=1" \
    "$REAL_BASH" -- "$ROOT/scripts/test-ci-local.sh" 2>&1)" || LAST_RC=$?
  assert_rc 1 "EDITBAY_CI_TEST_JOBS=$bad_jobs fails closed"
  assert_match "EDITBAY_CI_TEST_JOBS must be a positive integer" "bad EDITBAY_CI_TEST_JOBS=$bad_jobs msg"
done
if [[ -n "$(ls -A -- "$JOBS_TMP")" ]]; then
  fail "failed EDITBAY_CI_TEST_JOBS validation leaked temp entries in $JOBS_TMP"
fi
pass "non-shim python3 discovery, orphan integration-test guard, and EDITBAY_CI_TEST_JOBS validation"
}

group_12() {
# 12. Adversarial pre-set BASH_FUNC_*, SHELLOPTS/BASHOPTS/TMOUT/IFS, Bash 5.3 FD-preserving
#     unset BASH_XTRACEFD, POSIXLY_CORRECT smuggling, colon-HOME & relative-PATH hardening
make_fixture_case "sec12-hostile" 1 1 0

local hijack_log="$FX_DIR/hijack.log"
local sec12_out="$FX_DIR/run.out"
local sec12_err="$FX_DIR/run.err"
local probe_cwd="$FX_DIR/probe-cwd"
local colon_decoy_dir="$FX_DIR/colon-decoy"
local colon_home="${colon_decoy_dir}:tail"
local colon_hits="$FX_DIR/colon-decoy.hits"
local relpath_cwd="$FX_DIR/relpath-cwd"
local relpath_hits="$FX_DIR/relpath-decoy.hits"
local active_repo="${_EDITBAY_CI_ACTIVE_REPO:-$ROOT}"

mkdir -p -m 700 -- "$probe_cwd" "$colon_decoy_dir" "$relpath_cwd"
# Harmless file matching `a*b` so an unquoted glob during function scrubbing fails visibly.
: > "$probe_cwd/a1b"
: > "$FX_REPO/a1b"
# Extra script discovered via Stage 1 `scripts/*.sh` glob (proves GLOBIGNORE='*' + noglob scrubbed).
printf '#!/usr/bin/env bash\nexit 0\n' > "$FX_REPO/scripts/extra-glob.sh"
chmod 0755 "$FX_REPO/scripts/extra-glob.sh"

# Child probe executed by ci-local.sh Stage 6: verifies zero inherited functions/options/env/FDs.
cat > "$FX_REPO/scripts/test-ci-local.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
if [[ -n "\$(compgen -A function || true)" ]]; then
  echo "CHILD_FUNC_LEAK:\$(compgen -A function | tr '\n' ',')" >&2
  exit 1
fi
for opt_ch in a C f k; do
  if [[ "\$-" == *"\$opt_ch"* ]]; then
    echo "CHILD_OPT_LEAK:\$opt_ch (\$-)" >&2
    exit 1
  fi
done
if [[ "\$IFS" != \$' \t\n' ]]; then
  echo "CHILD_IFS_LEAK" >&2
  exit 1
fi
if shopt -q nocasematch || shopt -q inherit_errexit || shopt -q localvar_inherit || shopt -q varredir_close; then
  echo "CHILD_SHOPT_LEAK" >&2
  exit 1
fi
"$REAL_PYTHON3" -I -B - "$colon_decoy_dir" <<'PY'
import fcntl
import os
import sys

colon_decoy_dir = sys.argv[1]
banned = {
    "POSIXLY_CORRECT", "TMOUT", "SHELLOPTS", "BASHOPTS",
    "GLOBIGNORE", "FUNCNEST", "BASH_COMPAT", "BASH_XTRACEFD", "PS4",
    "TAR_OPTIONS", "UNZIP", "UNZIPOPT", "GZIP", "BZIP", "BZIP2",
    "XZ_OPT", "XZ_DEFAULTS",
    "CI_WORK", "EMPTY_IGNORE", "PINNED_IGNORE", "STRICT",
    "REPO_DIR", "PYTHON3_BIN", "CANON_HOME", "IN_GIT_REPO",
}
bad = [
    k for k in os.environ
    if k.startswith("BASH_FUNC_")
    or k.startswith(("_editbay_ci_", "_fleet_ci_"))
    or k in banned
]
if bad:
    sys.stderr.write("CHILD_ENV_LEAK:" + ",".join(sorted(bad)) + "\n")
    sys.exit(1)
if colon_decoy_dir in os.environ.get("PATH", "").split(":"):
    sys.stderr.write("CHILD_COLON_PATH_LEAK\n")
    sys.exit(1)
extra_fds = []
for fd in range(3, 1024):
    try:
        fcntl.fcntl(fd, fcntl.F_GETFD)
        extra_fds.append(fd)
    except OSError:
        pass
if extra_fds:
    sys.stderr.write("CHILD_FD_LEAK:" + ",".join(map(str, extra_fds)) + "\n")
    sys.exit(1)
PY
echo "EDITBAY_G12_CHILD_PROBE_OK"
EOF
chmod 0755 "$FX_REPO/scripts/test-ci-local.sh"
init_git_fixture "$FX_REPO"

_g12_run_hostile() {
  local mode="$1" cwd="$2"
  shift 2
  rm -f -- "$hijack_log"
  "$REAL_PYTHON3" -I -B - "$mode" "$cwd" "$hijack_log" "$REAL_PRINTF" "$@" <<'PY'
import os
import subprocess
import sys

mode, cwd, hijack_log, printf_bin = sys.argv[1:5]
rest = sys.argv[5:]
if "--" not in rest:
    sys.stderr.write("_g12_run_hostile internal error: missing '--'\n")
    sys.exit(2)
sep = rest.index("--")
extra_kvs = rest[:sep]
cmd = rest[sep + 1 :]


def sh_single_quote(s):
    return "'" + s.replace("'", "'\"'\"'") + "'"


def make_func_body(name):
    q_name = sh_single_quote(name)
    q_log = sh_single_quote(hijack_log)
    q_pf = sh_single_quote(printf_bin)
    return (
        f"() {{ {q_pf} 'HIJACK_%s\\n' {q_name} >> {q_log}; "
        f"{q_pf} 'HIJACK_%s\\n' {q_name} >&2; return 0; }}"
    )


env = {
    "LANG": "C.UTF-8",
    "LC_ALL": "C.UTF-8",
}

close_stdin = False
if mode in ("full", "full_closed_stdin"):
    shadow_names = [
        "set", "unset", "builtin", "command", "compgen", "read", "true", ":",
        "shopt", "export", "exec", "printf", "exit", "wait", "env", "readlink",
        "dirname", "basename", "cd", "umask", "mkdir", "rm", "chmod", "sh",
        "git", "python3", "gitleaks", "cargo", "sha256sum", "bash", "find",
        "mktemp", "stat", "awk", "cc", "pkg-config", "ffmpeg", "ffprobe",
        "-f", "--", "-e", "-v", "a:b", "a*b",
    ]
    for name in shadow_names:
        env[f"BASH_FUNC_{name}%%"] = make_func_body(name)
    if mode == "full_closed_stdin":
        env["SHELLOPTS"] = "errexit:allexport:noclobber:noglob:keyword"
        close_stdin = True
    else:
        env["SHELLOPTS"] = "allexport:noclobber:noglob:keyword"
    env["BASHOPTS"] = "nocasematch:localvar_inherit:varredir_close"
    env["TMOUT"] = "1"
    env["IFS"] = "a:e:"
    env["GLOBIGNORE"] = "*"
    env["FUNCNEST"] = "2"
    env["BASH_COMPAT"] = "4.2"
    env["BASH_XTRACEFD"] = "2"
    env["PS4"] = "HOSTILE_PS4+"
    env["TAR_OPTIONS"] = "--checkpoint=1 --checkpoint-action=exec=false"
    env["UNZIP"] = "-Z"
    env["UNZIPOPT"] = "-Z"
    env["GZIP"] = "--invalid-hostile-gzip-opt"
    env["BZIP"] = "--invalid-hostile-bzip-opt"
    env["BZIP2"] = "--invalid-hostile-bzip2-opt"
    env["XZ_OPT"] = "--invalid-hostile-xz-opt"
    env["XZ_DEFAULTS"] = "--invalid-hostile-xz-defaults"
elif mode == "smuggle_one":
    env["POSIXLY_CORRECT"] = "1"
    env["BASH_FUNC_my-cmd%%"] = make_func_body("my-cmd")
elif mode == "smuggle_empty":
    env["POSIXLY_CORRECT"] = ""
    env["BASH_FUNC_my-cmd%%"] = make_func_body("my-cmd")
elif mode == "posix_valid":
    env["POSIXLY_CORRECT"] = "1"
    for name in (
        "builtin", "command", "compgen", "read", "true", "shopt", "env",
        "readlink", "dirname", "basename", "cd", "umask", "mkdir", "rm",
        "chmod", "sh", "git", "python3", "gitleaks", "cargo", "sha256sum",
        "find", "mktemp", "stat", "awk", "cc", "ffmpeg", "ffprobe",
    ):
        env[f"BASH_FUNC_{name}%%"] = make_func_body(name)
else:
    sys.stderr.write(f"_g12_run_hostile internal error: unknown mode {mode!r}\n")
    sys.exit(2)

for kv in extra_kvs:
    k, v = kv.split("=", 1)
    env[k] = v

if "HOME" not in env or "PATH" not in env:
    sys.stderr.write("_g12_run_hostile internal error: HOME and PATH must be set explicitly\n")
    sys.exit(2)


def _close_fd0():
    try:
        os.close(0)
    except OSError:
        pass


proc = subprocess.run(
    cmd,
    cwd=cwd,
    env=env,
    stdin=None if close_stdin else subprocess.DEVNULL,
    close_fds=True,
    preexec_fn=_close_fd0 if close_stdin else None,
)
sys.exit(proc.returncode)
PY
}

_g12_run_clean_env() {
  local cwd="$1"
  shift
  "$REAL_PYTHON3" -I -B - "$cwd" "$@" <<'PY'
import subprocess
import sys

cwd = sys.argv[1]
rest = sys.argv[2:]
if "--" not in rest:
    sys.stderr.write("_g12_run_clean_env internal error: missing '--'\n")
    sys.exit(2)
sep = rest.index("--")
env = {
    "LANG": "C.UTF-8",
    "LC_ALL": "C.UTF-8",
}
for kv in rest[:sep]:
    k, v = kv.split("=", 1)
    env[k] = v
if "HOME" not in env or "PATH" not in env:
    sys.stderr.write("_g12_run_clean_env internal error: HOME and PATH must be set explicitly\n")
    sys.exit(2)
proc = subprocess.run(
    rest[sep + 1 :],
    cwd=cwd,
    env=env,
    stdin=subprocess.DEVNULL,
    close_fds=True,
)
sys.exit(proc.returncode)
PY
}

_g12_assert_no_hijack() {
  local label="$1"
  if [[ -s "$hijack_log" ]]; then
    fail "$label: hostile BASH_FUNC_* executed! hijack_log=$(cat -- "$hijack_log")"
  fi
}

# 12.0 Positive control: prove hostile shadows load cleanly with zero bash import errors,
#      hijack an unhardened bash shell (including exec/exit/gitleaks/git/python3/cargo),
#      and activate all hostile SHELLOPTS/BASHOPTS/env vars.
local rc=0 out="" opts_line="" expected_hit="" flag_ch="" expected_fn=""
out="$(
  _g12_run_hostile full "$probe_cwd" \
    "HOME=$FX_HOME" "PATH=$FX_BIN" \
    -- "$REAL_BASH" -c '
      pf="$1"
      set -e
      unset -f gitleaks
      builtin true
      command true
      compgen -A function
      shopt -q nocasematch
      exec /bin/false
      exit 42
      gitleaks_rc=0
      gitleaks || gitleaks_rc=$?
      git status
      python3 -c "import sys; sys.exit(99)"
      cargo --version
      readlink /tmp
      env
      "$pf" "GL_RC:%d\n" "$gitleaks_rc"
      "$pf" "OPTS:%s\n" "$-"
      "$pf" "TMOUT:%s\n" "$TMOUT"
      "$pf" "GLOBIGNORE:%s\n" "$GLOBIGNORE"
      "$pf" "FUNCNEST:%s\n" "$FUNCNEST"
      "$pf" "BASH_COMPAT:%s\n" "$BASH_COMPAT"
      "$pf" "BASH_XTRACEFD:%s\n" "$BASH_XTRACEFD"
      "$pf" "PS4:%s\n" "$PS4"
      "$pf" "TAR_OPTIONS:%s\n" "$TAR_OPTIONS"
      "$pf" "UNZIP:%s\n" "$UNZIP"
      "$pf" "UNZIPOPT:%s\n" "$UNZIPOPT"
      "$pf" "GZIP:%s\n" "$GZIP"
      "$pf" "BZIP:%s\n" "$BZIP"
      "$pf" "BZIP2:%s\n" "$BZIP2"
      "$pf" "XZ_OPT:%s\n" "$XZ_OPT"
      "$pf" "XZ_DEFAULTS:%s\n" "$XZ_DEFAULTS"
      POSIXLY_CORRECT=1
      unset -f -- unset builtin command compgen shopt
      set +o posix +o keyword
      if builtin shopt -q nocasematch; then "$pf" "NOCASEMATCH:on\n"; fi
      if builtin shopt -q localvar_inherit; then "$pf" "LOCALVAR_INHERIT:on\n"; fi
      if builtin shopt -q varredir_close; then "$pf" "VARREDIR_CLOSE:on\n"; fi
      "$pf" "FUNCS_START\n"
      builtin compgen -A function
      "$pf" "FUNCS_END\n"
    ' _ "$REAL_PRINTF" 2>&1
)" || rc=$?
(( rc == 0 )) || fail "12.0 positive control failed (rc=$rc): $out"
if grep -Fq "error importing function definition" <<< "$out"; then
  fail "12.0 positive control had bash import errors: $out"
fi
[[ -s "$hijack_log" ]] || fail "12.0 positive control expected hijack_log to be populated"
for expected_hit in \
  HIJACK_set HIJACK_unset HIJACK_builtin HIJACK_command HIJACK_compgen \
  HIJACK_shopt HIJACK_exec HIJACK_exit HIJACK_gitleaks HIJACK_git \
  HIJACK_python3 HIJACK_cargo HIJACK_readlink HIJACK_env; do
  grep -Fxq "$expected_hit" "$hijack_log" || fail "12.0 positive control missing $expected_hit in hijack_log"
done
grep -Fq "GL_RC:0" <<< "$out" || fail "12.0 positive control expected hijacked gitleaks rc=0: $out"
# Note: Bash resets inherited IFS to $' \t\n' at startup; _g12_run_hostile still injects
# IFS='a:e:' (matching fleet-ci Section 6) and the Stage 6 child probe verifies IFS=$' \t\n'.
grep -Fq "TMOUT:1" <<< "$out" || fail "12.0 positive control expected TMOUT=1: $out"
grep -Fq "GLOBIGNORE:*" <<< "$out" || fail "12.0 positive control expected GLOBIGNORE=*: $out"
grep -Fq "FUNCNEST:2" <<< "$out" || fail "12.0 positive control expected FUNCNEST=2: $out"
grep -Fq "BASH_COMPAT:4.2" <<< "$out" || fail "12.0 positive control expected BASH_COMPAT=4.2: $out"
grep -Fq "BASH_XTRACEFD:2" <<< "$out" || fail "12.0 positive control expected BASH_XTRACEFD=2: $out"
grep -Fq "PS4:HOSTILE_PS4+" <<< "$out" || fail "12.0 positive control expected PS4=HOSTILE_PS4+: $out"
grep -Fq "TAR_OPTIONS:--checkpoint=1 --checkpoint-action=exec=false" <<< "$out" || fail "12.0 positive control expected TAR_OPTIONS: $out"
grep -Fq "UNZIP:-Z" <<< "$out" || fail "12.0 positive control expected UNZIP=-Z: $out"
grep -Fq "UNZIPOPT:-Z" <<< "$out" || fail "12.0 positive control expected UNZIPOPT=-Z: $out"
grep -Fq "GZIP:--invalid-hostile-gzip-opt" <<< "$out" || fail "12.0 positive control expected GZIP: $out"
grep -Fq "BZIP:--invalid-hostile-bzip-opt" <<< "$out" || fail "12.0 positive control expected BZIP: $out"
grep -Fq "BZIP2:--invalid-hostile-bzip2-opt" <<< "$out" || fail "12.0 positive control expected BZIP2: $out"
grep -Fq "XZ_OPT:--invalid-hostile-xz-opt" <<< "$out" || fail "12.0 positive control expected XZ_OPT: $out"
grep -Fq "XZ_DEFAULTS:--invalid-hostile-xz-defaults" <<< "$out" || fail "12.0 positive control expected XZ_DEFAULTS: $out"
grep -Fq "NOCASEMATCH:on" <<< "$out" || fail "12.0 positive control expected nocasematch on: $out"
grep -Fq "LOCALVAR_INHERIT:on" <<< "$out" || fail "12.0 positive control expected localvar_inherit on: $out"
grep -Fq "VARREDIR_CLOSE:on" <<< "$out" || fail "12.0 positive control expected varredir_close on: $out"
opts_line="$(grep -m1 '^OPTS:' <<< "$out" || true)"
for flag_ch in a C f k; do
  [[ "$opts_line" == *"$flag_ch"* ]] || fail "12.0 positive control missing shell opt '$flag_ch' in '$opts_line'"
done
for expected_fn in \
  set read true : export exec printf exit wait env readlink dirname basename \
  cd umask mkdir rm chmod sh git python3 gitleaks cargo sha256sum bash find \
  mktemp stat awk cc pkg-config ffmpeg ffprobe -f -- -e -v a:b 'a*b'; do
  grep -Fxq -- "$expected_fn" <<< "$out" || fail "12.0 positive control missing imported function '$expected_fn'"
done

# 12.0b Positive controls for full_closed_stdin (closed FD 0 + errexit) and Bash >= 5.3 bare unset BASH_XTRACEFD FD-drop
rc=0
out="$(
  _g12_run_hostile full_closed_stdin "$probe_cwd" \
    "HOME=$FX_HOME" "PATH=$FX_BIN" \
    -- "$REAL_BASH" -c '
      POSIXLY_CORRECT=1
      unset -f -- unset builtin set
      set +o posix
      if { builtin true 9<&0; } 2>/dev/null; then
        "$1" "FD0_OPEN\n"
      else
        "$1" "FD0_CLOSED\n"
      fi
      "$1" "OPTS:%s\n" "$-"
    ' _ "$REAL_PRINTF" 2>&1
)" || rc=$?
(( rc == 0 )) || fail "12.0b full_closed_stdin positive control failed (rc=$rc): $out"
_g12_assert_no_hijack "12.0b full_closed_stdin positive control"
grep -Fxq "FD0_CLOSED" <<< "$out" || fail "12.0b expected FD0_CLOSED under full_closed_stdin: $out"
opts_line="$(grep -m1 '^OPTS:' <<< "$out" || true)"
[[ "$opts_line" == *e* ]] || fail "12.0b expected errexit ('e') in '$opts_line'"

if (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 3) )); then
  rc=0
  _g12_run_clean_env "$probe_cwd" \
    "HOME=$FX_HOME" "PATH=$FX_BIN" "BASH_XTRACEFD=2" \
    -- "$REAL_BASH" -c 'builtin unset -v -- BASH_XTRACEFD; echo "OUT_OK"; echo "ERR_LOST" >&2' \
    > "$sec12_out" 2> "$sec12_err" || rc=$?
  (( rc != 0 )) || fail "12.0b expected bare unset BASH_XTRACEFD=2 stderr write to fail on Bash ${BASH_VERSION}"
  grep -Fq "OUT_OK" "$sec12_out" || fail "12.0b expected OUT_OK on stdout under bare BASH_XTRACEFD=2"
  [[ ! -s "$sec12_err" ]] || fail "12.0b expected empty stderr after bare unset BASH_XTRACEFD=2; got: $(cat -- "$sec12_err")"

  rc=0
  _g12_run_clean_env "$probe_cwd" \
    "HOME=$FX_HOME" "PATH=$FX_BIN" "BASH_XTRACEFD=1" \
    -- "$REAL_BASH" -c 'builtin unset -v -- BASH_XTRACEFD; echo "ERR_OK" >&2; echo "OUT_LOST"' \
    > "$sec12_out" 2> "$sec12_err" || rc=$?
  (( rc != 0 )) || fail "12.0b expected bare unset BASH_XTRACEFD=1 stdout write to fail on Bash ${BASH_VERSION}"
  grep -Fq "ERR_OK" "$sec12_err" || fail "12.0b expected ERR_OK on stderr under bare BASH_XTRACEFD=1"
  [[ ! -s "$sec12_out" ]] || fail "12.0b expected empty stdout after bare unset BASH_XTRACEFD=1; got: $(cat -- "$sec12_out")"
fi

# 12.1 Clean fixture under full hostile shadows + Bash 5.3 FD preservation (BASH_XTRACEFD=2 closed-stdin & BASH_XTRACEFD=1)
local case_spec="" h_mode="" xfd="" case_lbl=""
for case_spec in "full_closed_stdin|2" "full|1"; do
  IFS='|' read -r h_mode xfd <<< "$case_spec"
  case_lbl="12.1($h_mode,BASH_XTRACEFD=$xfd)"
  rc=0
  _g12_run_hostile "$h_mode" "$FX_REPO" \
    "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$FX_REPO" "_EDITBAY_CI_ACTIVE_REPO=$active_repo" \
    "BASH_XTRACEFD=$xfd" \
    -- "$REAL_BASH" -- "$CI_LOCAL" \
    > "$sec12_out" 2> "$sec12_err" || rc=$?
  (( rc == 0 )) || fail "$case_lbl clean pass failed (rc=$rc) out=$(cat -- "$sec12_out") err=$(cat -- "$sec12_err")"
  _g12_assert_no_hijack "$case_lbl"
  grep -Fq "EDITBAY_G12_CHILD_PROBE_OK" "$sec12_out" || fail "$case_lbl missing EDITBAY_G12_CHILD_PROBE_OK on stdout"
  grep -Fq "bash -n -- scripts/extra-glob.sh" "$sec12_out" || fail "$case_lbl missing Stage 1 globbed extra-glob.sh on stdout"
  grep -Fq "ALL STAGES PASSED" "$sec12_out" || fail "$case_lbl missing ALL STAGES PASSED on stdout"
  grep -Fq "no leaks found" "$sec12_err" || fail "$case_lbl missing gitleaks stderr output"
done

# 12.2 Fail-closed die() stderr preservation (BASH_XTRACEFD=2 closed-stdin & BASH_XTRACEFD=1)
#      + non-vacuous BASHOPTS=nocasematch / die_usage() exit-2 verification (--SKIP-GITLEAKS)
for case_spec in "full_closed_stdin|2" "full|1"; do
  IFS='|' read -r h_mode xfd <<< "$case_spec"
  case_lbl="12.2($h_mode,BASH_XTRACEFD=$xfd)"
  rc=0
  _g12_run_hostile "$h_mode" "$FX_REPO" \
    "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$FX_REPO" "_EDITBAY_CI_ACTIVE_REPO=$active_repo" \
    "BASH_XTRACEFD=$xfd" \
    -- "$REAL_BASH" -- "$CI_LOCAL" --strict --skip-gitleaks \
    > "$sec12_out" 2> "$sec12_err" || rc=$?
  (( rc == 1 )) || fail "$case_lbl expected rc=1, got $rc; out=$(cat -- "$sec12_out") err=$(cat -- "$sec12_err")"
  _g12_assert_no_hijack "$case_lbl"
  grep -Fq "ERROR [ci-local]: Refusing --skip-gitleaks" "$sec12_err" \
    || fail "$case_lbl lost stderr diagnostic; err=$(cat -- "$sec12_err") out=$(cat -- "$sec12_out")"
done

rc=0
_g12_run_hostile full "$FX_REPO" \
  "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_EDITBAY_CI_ACTIVE_REPO=$active_repo" \
  "BASH_XTRACEFD=2" \
  -- "$REAL_BASH" -- "$CI_LOCAL" --SKIP-GITLEAKS \
  > "$sec12_out" 2> "$sec12_err" || rc=$?
(( rc == 2 )) || fail "12.2 nocasematch --SKIP-GITLEAKS expected rc=2, got $rc; out=$(cat -- "$sec12_out") err=$(cat -- "$sec12_err")"
_g12_assert_no_hijack "12.2 nocasematch --SKIP-GITLEAKS"
[[ ! -s "$sec12_out" ]] || fail "12.2 nocasematch --SKIP-GITLEAKS expected empty stdout; got: $(cat -- "$sec12_out")"
grep -Fq "ERROR [ci-local]: Unknown option: --SKIP-GITLEAKS" "$sec12_err" \
  || fail "12.2 nocasematch --SKIP-GITLEAKS unexpected stderr: $(cat -- "$sec12_err")"

# 12.3 Non-vacuous dirty fixture fail-closed under full hostile shadows (gitleaks + env returning 0):
#      both untracked working-tree leak and committed HEAD history leak
printf '%s\n' "$SYNTH_LINE" > "$FX_REPO/src/sec12_untracked_leak.rs"
rc=0
_g12_run_hostile full "$FX_REPO" \
  "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_EDITBAY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$CI_LOCAL" \
  > "$sec12_out" 2> "$sec12_err" || rc=$?
rm -f -- "$FX_REPO/src/sec12_untracked_leak.rs"
(( rc == 1 )) || fail "12.3 dirty untracked fixture expected rc=1 under hostile shadows, got $rc"
_g12_assert_no_hijack "12.3 dirty untracked fixture"
grep -Eq "Scanning [0-9]+ unstaged/untracked working-tree file" "$sec12_out" \
  || fail "12.3 dirty untracked fixture missing working-tree scan header on stdout: $(cat -- "$sec12_out")"
grep -Fq "leaks found" "$sec12_err" \
  || fail "12.3 dirty untracked fixture missing 'leaks found' on stderr: $(cat -- "$sec12_err")"

local dirty_repo="$FX_DIR/dirty-repo"
populate_stub_repo "$dirty_repo"
printf '%s\n' "$SYNTH_LINE" > "$dirty_repo/src/committed_leak.rs"
init_git_fixture "$dirty_repo"
rc=0
_g12_run_hostile full "$dirty_repo" \
  "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$dirty_repo" "_EDITBAY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$CI_LOCAL" \
  > "$sec12_out" 2> "$sec12_err" || rc=$?
(( rc == 1 )) || fail "12.3 dirty committed fixture expected rc=1 under hostile shadows, got $rc"
_g12_assert_no_hijack "12.3 dirty committed fixture"
grep -Fq "Scanning HEAD commit history" "$sec12_out" \
  || fail "12.3 dirty committed fixture missing HEAD history scan header on stdout: $(cat -- "$sec12_out")"
grep -Fq "leaks found" "$sec12_err" \
  || fail "12.3 dirty committed fixture missing 'leaks found' on stderr: $(cat -- "$sec12_err")"

# 12.4 POSIXLY_CORRECT smuggling fail-closed (1, "", and 1 + BASH_XTRACEFD=2) + valid POSIXLY_CORRECT=1 pass
local smuggle_spec="" smuggle_mode="" smuggle_xfd=""
for smuggle_spec in "smuggle_one|" "smuggle_empty|" "smuggle_one|2"; do
  IFS='|' read -r smuggle_mode smuggle_xfd <<< "$smuggle_spec"
  case_lbl="12.4(${smuggle_mode}${smuggle_xfd:+,BASH_XTRACEFD=$smuggle_xfd})"
  local -a extra_smuggle=()
  if [[ -n "$smuggle_xfd" ]]; then
    extra_smuggle+=("BASH_XTRACEFD=$smuggle_xfd")
  fi
  rc=0
  _g12_run_hostile "$smuggle_mode" "$FX_REPO" \
    "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
    "FLEET_CI_REPO_DIR=$FX_REPO" "_EDITBAY_CI_ACTIVE_REPO=$active_repo" \
    "${extra_smuggle[@]+"${extra_smuggle[@]}"}" \
    -- "$REAL_BASH" -- "$CI_LOCAL" \
    > "$sec12_out" 2> "$sec12_err" || rc=$?
  (( rc == 1 )) || fail "$case_lbl expected rc=1, got $rc; out=$(cat -- "$sec12_out") err=$(cat -- "$sec12_err")"
  _g12_assert_no_hijack "$case_lbl"
  [[ ! -s "$sec12_out" ]] || fail "$case_lbl expected empty stdout (fail-closed before Stage 0); got: $(cat -- "$sec12_out")"
  grep -Fq "ERROR [ci-local]: refusing residual BASH_FUNC_* environment variable: BASH_FUNC_my-cmd%%" "$sec12_err" \
    || fail "$case_lbl unexpected stderr: $(cat -- "$sec12_err")"
done

rc=0
_g12_run_hostile posix_valid "$FX_REPO" \
  "HOME=$FX_HOME" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_EDITBAY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$CI_LOCAL" \
  > "$sec12_out" 2> "$sec12_err" || rc=$?
(( rc == 0 )) || fail "12.4 posix_valid expected rc=0, got $rc; out=$(cat -- "$sec12_out") err=$(cat -- "$sec12_err")"
_g12_assert_no_hijack "12.4 posix_valid"
if grep -Fq "error importing function definition" "$sec12_err"; then
  fail "12.4 posix_valid had bash function import errors: $(cat -- "$sec12_err")"
fi
grep -Fq "EDITBAY_G12_CHILD_PROBE_OK" "$sec12_out" || fail "12.4 posix_valid missing EDITBAY_G12_CHILD_PROBE_OK on stdout"
grep -Fq "ALL STAGES PASSED" "$sec12_out" || fail "12.4 posix_valid missing ALL STAGES PASSED on stdout"
grep -Fq "no leaks found" "$sec12_err" || fail "12.4 posix_valid missing gitleaks stderr output"

# 12.5 Non-vacuous colon-HOME rejection in bootstrap_path() + relative-PATH pre-CLI / pre-mem_field_mb guard
mkdir -p -m 700 -- \
  "$colon_home/.local/bin" \
  "$colon_home/.cargo/bin" \
  "$colon_home/.vite-plus/bin" \
  "$colon_home/.local/share/mise/shims"
local decoy_tool=""
for decoy_tool in git gitleaks python3 cargo sha256sum ffmpeg ffprobe bash; do
  cat > "$colon_decoy_dir/$decoy_tool" <<EOF
#!$REAL_BASH
printf 'COLON_DECOY_%s\n' "$decoy_tool" >> "$colon_hits"
exit 99
EOF
  chmod 0755 "$colon_decoy_dir/$decoy_tool"
done
rm -f -- "$colon_hits"

rc=0
_g12_run_clean_env "$FX_REPO" \
  "HOME=$colon_home" "PATH=$FX_BIN" "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_EDITBAY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$CI_LOCAL" \
  > "$sec12_out" 2> "$sec12_err" || rc=$?
(( rc == 0 )) || fail "12.5 colon-HOME run failed (rc=$rc); out=$(cat -- "$sec12_out") err=$(cat -- "$sec12_err")"
[[ ! -s "$colon_hits" ]] || fail "12.5 colon-HOME executed decoy binary: $(cat -- "$colon_hits")"
grep -Fq "EDITBAY_G12_CHILD_PROBE_OK" "$sec12_out" || fail "12.5 colon-HOME missing EDITBAY_G12_CHILD_PROBE_OK on stdout"
grep -Fq "ALL STAGES PASSED" "$sec12_out" || fail "12.5 colon-HOME missing ALL STAGES PASSED on stdout"
grep -Fq "no leaks found" "$sec12_err" || fail "12.5 colon-HOME missing gitleaks stderr output"

for decoy_tool in awk cat; do
  cat > "$relpath_cwd/$decoy_tool" <<EOF
#!$REAL_BASH
printf 'RELPATH_DECOY_%s\n' "$decoy_tool" >> "$relpath_hits"
exit 98
EOF
  chmod 0755 "$relpath_cwd/$decoy_tool"
done
rm -f -- "$relpath_hits"

rc=0
_g12_run_clean_env "$relpath_cwd" \
  "HOME=$FX_HOME" "PATH=.:$FX_BIN" "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_EDITBAY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$CI_LOCAL" --help \
  > "$sec12_out" 2> "$sec12_err" || rc=$?
(( rc == 0 )) || fail "12.5 relative-PATH --help failed (rc=$rc); out=$(cat -- "$sec12_out") err=$(cat -- "$sec12_err")"
[[ ! -s "$relpath_hits" ]] || fail "12.5 relative-PATH --help executed decoy: $(cat -- "$relpath_hits")"
grep -Fq "Usage: scripts/ci-local.sh" "$sec12_out" || fail "12.5 relative-PATH --help missing usage output"

rc=0
_g12_run_clean_env "$relpath_cwd" \
  "HOME=$FX_HOME" "PATH=.:$FX_BIN" "TMPDIR=$FX_TMP" \
  "FLEET_CI_REPO_DIR=$FX_REPO" "_EDITBAY_CI_ACTIVE_REPO=$active_repo" \
  -- "$REAL_BASH" -- "$CI_LOCAL" \
  > "$sec12_out" 2> "$sec12_err" || rc=$?
(( rc == 0 )) || fail "12.5 relative-PATH normal run failed (rc=$rc); out=$(cat -- "$sec12_out") err=$(cat -- "$sec12_err")"
[[ ! -s "$relpath_hits" ]] || fail "12.5 relative-PATH normal run executed decoy: $(cat -- "$relpath_hits")"
grep -Fq "EDITBAY_G12_CHILD_PROBE_OK" "$sec12_out" || fail "12.5 relative-PATH normal run missing EDITBAY_G12_CHILD_PROBE_OK"
grep -Fq "ALL STAGES PASSED" "$sec12_out" || fail "12.5 relative-PATH normal run missing ALL STAGES PASSED"
grep -Fq "no leaks found" "$sec12_err" || fail "12.5 relative-PATH normal run missing gitleaks stderr output"

# 12.6 Zero leaked scratch directories across FX_TMP, FX_HOME/.cache, and colon_home/.cache
[[ -d "$FX_TMP" && -z "$(ls -A -- "$FX_TMP")" ]] \
  || fail "12.6 FX_TMP missing or leaked entries: $(ls -A -- "$FX_TMP" 2>&1)"
[[ ! -d "$FX_HOME/.cache" || -z "$(ls -A -- "$FX_HOME/.cache")" ]] \
  || fail "12.6 FX_HOME/.cache leaked entries: $(ls -A -- "$FX_HOME/.cache")"
[[ -d "$colon_home/.cache" && -z "$(ls -A -- "$colon_home/.cache")" ]] \
  || fail "12.6 colon_home/.cache missing or leaked entries: $(ls -A -- "$colon_home/.cache" 2>&1)"

pass "adversarial pre-set BASH_FUNC_*, SHELLOPTS/BASHOPTS/TMOUT/IFS, Bash 5.3 FD-preserving unset BASH_XTRACEFD, POSIXLY_CORRECT smuggling, colon-HOME, and relative-PATH hardening"
}

# Run all 12 independent fixture groups in parallel (bounded for OOM-safety).
MAX_JOBS="${EDITBAY_CI_TEST_JOBS:-}"
if [[ -z "$MAX_JOBS" ]]; then
  if command -v nproc >/dev/null 2>&1; then
    _nproc="$(nproc 2>/dev/null || true)"
    if [[ "$_nproc" =~ ^[1-9][0-9]*$ ]]; then
      MAX_JOBS="$_nproc"
    else
      MAX_JOBS=4
    fi
  else
    MAX_JOBS=4
  fi
  if [[ -r /proc/meminfo ]]; then
    _total_mb="$(awk '$1 == "MemTotal:" { printf "%d\n", int($2 / 1024); exit }' /proc/meminfo)"
    _avail_mb="$(awk '$1 == "MemAvailable:" { printf "%d\n", int($2 / 1024); exit }' /proc/meminfo)"
    if [[ "$_total_mb" =~ ^[0-9]+$ ]] && (( _total_mb > 0 && _total_mb < 8192 )); then
      if [[ "$_avail_mb" =~ ^[0-9]+$ ]] && (( _avail_mb > 0 && _avail_mb < 1536 )); then
        if (( MAX_JOBS > 2 )); then MAX_JOBS=2; fi
      else
        if (( MAX_JOBS > 4 )); then MAX_JOBS=4; fi
      fi
    else
      if (( MAX_JOBS > 8 )); then MAX_JOBS=8; fi
    fi
  elif (( MAX_JOBS > 8 )); then
    MAX_JOBS=8
  fi
fi

ALL_GROUPS=(1 2 3 4 5 6 7 8 9 10 11 12)
# Launch heaviest groups first (LPT) to minimize tail latency, then report 1..12 in order.
LAUNCH_ORDER=(12 7 9 2 6 11 4 8 5 1 3 10)
(( ${#LAUNCH_ORDER[@]} == ${#ALL_GROUPS[@]} )) || fail "LAUNCH_ORDER and ALL_GROUPS count mismatch"

GROUP_LOGS="$TEST_ROOT/_group_logs"
mkdir -p -- "$GROUP_LOGS"
declare -A GROUP_BY_PID=()
declare -A GROUP_RCS=()

_reap_one() {
  (( ${#ACTIVE_PIDS[@]} > 0 )) || return 0
  local done_pid="" rc=0
  if (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1) )); then
    wait -n -p done_pid "${ACTIVE_PIDS[@]}" || rc=$?
    if [[ -z "$done_pid" || -z "${GROUP_BY_PID[$done_pid]+x}" ]]; then
      done_pid="${ACTIVE_PIDS[0]}"
      rc=0
      wait "$done_pid" || rc=$?
    fi
  else
    done_pid="${ACTIVE_PIDS[0]}"
    wait "$done_pid" || rc=$?
  fi
  local done_group="${GROUP_BY_PID[$done_pid]}"
  GROUP_RCS["$done_group"]="$rc"
  unset 'GROUP_BY_PID[$done_pid]'
  local -a next_active=()
  local p=""
  for p in "${ACTIVE_PIDS[@]+"${ACTIVE_PIDS[@]}"}"; do
    if [[ "$p" != "$done_pid" ]]; then
      next_active+=("$p")
    fi
  done
  ACTIVE_PIDS=("${next_active[@]+"${next_active[@]}"}")
}

for g in "${LAUNCH_ORDER[@]}"; do
  while (( ${#ACTIVE_PIDS[@]} >= MAX_JOBS )); do
    _reap_one
  done
  rm -f -- "$GROUP_LOGS/${g}.ok"
  (
    trap - EXIT INT TERM HUP
    CLEANUP_DONE=1
    ACTIVE_PIDS=()
    "group_${g}"
    : > "$GROUP_LOGS/${g}.ok"
  ) >"$GROUP_LOGS/${g}.out" 2>&1 &
  pid=$!
  GROUP_BY_PID["$pid"]="$g"
  ACTIVE_PIDS+=("$pid")
done

while (( ${#ACTIVE_PIDS[@]} > 0 )); do
  _reap_one
done

FAILED=0
PASS_COUNT=0
for g in "${ALL_GROUPS[@]}"; do
  rc="${GROUP_RCS[$g]:-1}"
  has_ok=0
  if [[ -f "$GROUP_LOGS/${g}.ok" ]]; then
    has_ok=1
  fi
  if (( rc == 0 && has_ok == 1 )); then
    cat -- "$GROUP_LOGS/${g}.out"
    PASS_COUNT=$((PASS_COUNT + 1))
  else
    if [[ -s "$GROUP_LOGS/${g}.out" ]]; then
      cat -- "$GROUP_LOGS/${g}.out" >&2
    fi
    printf 'FAIL: group_%s failed (exit=%s, ok_sentinel=%d)\n' "$g" "$rc" "$has_ok" >&2
    FAILED=1
  fi
done
if (( FAILED != 0 || PASS_COUNT != ${#ALL_GROUPS[@]} )); then
  exit 1
fi

printf '\nALL %d EDITBAY CI-LOCAL REGRESSION GROUPS PASSED\n' "$PASS_COUNT"
