#!/usr/bin/env bash
set -euo pipefail

# EditBay host prerequisite and installation diagnostic tool.
# Default mode is strictly O(1) and zero-write (never creates directories or lock files).

SCRIPT_NAME="doctor.sh"
MODE="all"
PREFIX=""
VERIFY_INSTALL=0

FAIL_COUNT=0
WARN_COUNT=0
MISSING_PKGS=()

usage() {
  cat <<'EOF'
Usage: doctor.sh [OPTIONS]

Check Linux/Omarchy build prerequisites, runtime dependencies, and any local
EditBay installation.

Options:
  --mode <source|installed|all>  Check scope (default: all)
  --prefix <DIR>                 Installed bundle prefix (default: $HOME/.local/opt/editbay)
  --verify-install               Run editbay-install verify on an existing writable prefix
                                 (acquires <prefix>/.install.lock and hashes the ~229 MB bundle)
  -h, --help                     Show this help message and exit 0

Exit codes:
  0  All required checks passed (warnings or informational notices may appear)
  1  One or more required checks failed
  2  Invalid command-line arguments
EOF
}

die_usage() {
  printf '%s: %s\n' "$SCRIPT_NAME" "$1" >&2
  printf "Run '%s --help' for usage.\n" "$SCRIPT_NAME" >&2
  exit 2
}

ok()   { printf '[OK]   %s\n' "$1"; }
warn() { WARN_COUNT=$((WARN_COUNT + 1)); printf '[WARN] %s\n' "$1"; }
fail() { FAIL_COUNT=$((FAIL_COUNT + 1)); printf '[FAIL] %s\n' "$1"; }
info() { printf '[INFO] %s\n' "$1"; }
skip() { printf '[SKIP] %s\n' "$1"; }

add_missing_pkg() {
  local pkg="$1"
  local existing
  if [ "${#MISSING_PKGS[@]}" -gt 0 ]; then
    for existing in "${MISSING_PKGS[@]}"; do
      if [ "$existing" = "$pkg" ]; then
        return 0
      fi
    done
  fi
  MISSING_PKGS+=("$pkg")
}

# Parse CLI arguments
while [ "$#" -gt 0 ]; do
  case "$1" in
    -h|--help)
      usage
      exit 0
      ;;
    --mode)
      [ "$#" -ge 2 ] || die_usage "missing value for --mode"
      MODE="$2"
      shift 2
      ;;
    --mode=*)
      MODE="${1#--mode=}"
      shift
      ;;
    --prefix)
      [ "$#" -ge 2 ] || die_usage "missing value for --prefix"
      [ -n "$2" ] || die_usage "--prefix must not be empty"
      PREFIX="$2"
      shift 2
      ;;
    --prefix=*)
      PREFIX="${1#--prefix=}"
      [ -n "$PREFIX" ] || die_usage "--prefix must not be empty"
      shift
      ;;
    --verify-install)
      VERIFY_INSTALL=1
      shift
      ;;
    *)
      die_usage "unknown option: $1"
      ;;
  esac
done

case "$MODE" in
  source|installed|all) ;;
  *) die_usage "invalid --mode '$MODE' (expected: source, installed, or all)" ;;
esac

if [ -z "$PREFIX" ]; then
  if [ -n "${HOME:-}" ]; then
    PREFIX="${HOME%/}/.local/opt/editbay"
  else
    die_usage "HOME is unset; pass --prefix <DIR> explicitly"
  fi
fi

# Resolve repo root relative to this script (handles symlinks safely)
SCRIPT_REAL="$(readlink -f -- "$0" 2>/dev/null || printf '%s' "$0")"
REPO_ROOT="$(CDPATH= cd -- "$(dirname -- "$SCRIPT_REAL")/.." 2>/dev/null && pwd -P || printf '.')"

version_ge() {
  # Compare dotted numeric version $1 >= $2.$3
  local actual="$1"
  local req_major="$2"
  local req_minor="$3"
  local clean="${actual%%-*}"
  local major="${clean%%.*}"
  local rest="${clean#*.}"
  local minor="${rest%%.*}"
  case "$major" in ''|*[!0-9]*) return 1 ;; esac
  case "$minor" in ''|*[!0-9]*) minor=0 ;; esac
  if [ "$major" -gt "$req_major" ]; then
    return 0
  elif [ "$major" -eq "$req_major" ] && [ "$minor" -ge "$req_minor" ]; then
    return 0
  fi
  return 1
}

check_host() {
  printf '== Host Environment ==\n'
  local os arch
  os="$(uname -s 2>/dev/null || printf 'unknown')"
  arch="$(uname -m 2>/dev/null || printf 'unknown')"
  if [ "$os" = "Linux" ]; then
    case "$arch" in
      x86_64|aarch64)
        ok "Platform: $os $arch"
        ;;
      *)
        warn "Platform: $os $arch (EditBay targets x86_64 and aarch64 Linux)"
        ;;
    esac
  else
    fail "Platform: $os $arch (EditBay requires Linux x86_64 or aarch64)"
  fi

  local avail_kb avail_gb
  if [ -n "${HOME:-}" ] && avail_kb="$(df -Pk -- "$HOME" 2>/dev/null | awk 'NR==2 {print $4}')"; then
    case "$avail_kb" in
      ''|*[!0-9]*)
        warn "Could not parse free disk space on HOME"
        ;;
      *)
        avail_gb=$((avail_kb / 1048576))
        if [ "$avail_kb" -ge 5242880 ]; then
          ok "Free disk on HOME: ~${avail_gb} GiB (>= 5 GiB recommended for Rust builds)"
        else
          warn "Free disk on HOME: ~${avail_gb} GiB (< 5 GiB; Rust debug/release builds need several GiB)"
        fi
        ;;
    esac
  else
    warn "Could not determine free disk space on HOME"
  fi
}

check_source_prereqs() {
  printf '\n== Source Build and Runtime Prerequisites ==\n'

  # Detect code-less default branch checkout
  if [ -d "$REPO_ROOT/.git" ] || [ -f "$REPO_ROOT/.git" ]; then
    if [ -f "$REPO_ROOT/Cargo.toml" ]; then
      ok "Source checkout contains Cargo.toml ($REPO_ROOT)"
    else
      warn "Current checkout lacks Cargo.toml (code-less master). Switch to the runnable release branch: git checkout release/v0.1.0-prep"
    fi
  fi

  # Rust toolchain >= 1.95 (avoid recommending pacman 'rust' when rustup manages toolchains)
  local has_rustup=0
  if command -v rustup >/dev/null 2>&1; then
    has_rustup=1
  fi
  if command -v rustc >/dev/null 2>&1; then
    local rustc_out rustc_ver
    rustc_out="$(rustc --version 2>/dev/null || true)"
    rustc_ver="$(printf '%s' "$rustc_out" | awk '{print $2}')"
    if [ -n "$rustc_ver" ] && version_ge "$rustc_ver" 1 95; then
      ok "rustc $rustc_ver (>= 1.95 required)"
    elif [ "$has_rustup" -eq 1 ]; then
      fail "rustc ${rustc_ver:-unknown} is older than required 1.95 (run: rustup update stable)"
    else
      fail "rustc ${rustc_ver:-unknown} is older than required 1.95 (install/update Arch package 'rust' or rustup >= 1.95)"
      add_missing_pkg "rust"
    fi
  else
    if [ "$has_rustup" -eq 1 ]; then
      fail "rustc not found (rustup detected; run: rustup toolchain install stable && rustup default stable)"
    else
      fail "rustc not found (Rust >= 1.95 required)"
      add_missing_pkg "rust"
    fi
  fi

  if command -v cargo >/dev/null 2>&1; then
    local cargo_ver
    cargo_ver="$(cargo --version 2>/dev/null | awk '{print $2}' || true)"
    ok "cargo ${cargo_ver:-found}"
  else
    if [ "$has_rustup" -eq 1 ]; then
      fail "cargo not found (rustup detected; run: rustup default stable)"
    else
      fail "cargo not found (Rust >= 1.95 required)"
      add_missing_pkg "rust"
    fi
  fi

  # C11 compiler
  if command -v cc >/dev/null 2>&1; then
    ok "C compiler (cc) found"
  else
    fail "C compiler (cc) not found (required for native FFmpeg/PipeWire adapters)"
    add_missing_pkg "base-devel"
  fi

  # clang / libclang (required by bindgen/clang-sys for pipewire-sys and libspa-sys)
  local has_clang=0 has_libclang=0
  if command -v clang >/dev/null 2>&1; then
    has_clang=1
  fi
  if [ -n "${LIBCLANG_PATH-}" ] && [ -e "${LIBCLANG_PATH}" ]; then
    has_libclang=1
  elif compgen -G "/usr/lib/libclang.so*" >/dev/null 2>&1 || compgen -G "/usr/lib64/libclang.so*" >/dev/null 2>&1; then
    has_libclang=1
  fi
  if [ "$has_clang" -eq 1 ] && [ "$has_libclang" -eq 1 ]; then
    ok "clang and libclang found (required by pipewire-sys/libspa-sys bindgen)"
  else
    fail "clang/libclang not found (required by pipewire-sys/libspa-sys bindgen; install Arch package 'clang' or set LIBCLANG_PATH)"
    add_missing_pkg "clang"
  fi

  # pkg-config and native development libraries
  if command -v pkg-config >/dev/null 2>&1; then
    ok "pkg-config found"

    # Five FFmpeg pkg-config libraries (Arch package: ffmpeg)
    local ff_lib ff_missing=()
    for ff_lib in libavformat libavcodec libavutil libswscale libswresample; do
      if ! pkg-config --exists "$ff_lib" 2>/dev/null; then
        ff_missing+=("$ff_lib")
      fi
    done
    if [ "${#ff_missing[@]}" -eq 0 ]; then
      ok "Five FFmpeg pkg-config libraries found (libavformat, libavcodec, libavutil, libswscale, libswresample)"
    else
      fail "Missing FFmpeg pkg-config libraries: ${ff_missing[*]} (install Arch package 'ffmpeg')"
      add_missing_pkg "ffmpeg"
    fi

    # PipeWire >= 1.4.0 and SPA headers
    if pkg-config --atleast-version=1.4.0 libpipewire-0.3 2>/dev/null; then
      local pw_ver
      pw_ver="$(pkg-config --modversion libpipewire-0.3 2>/dev/null || printf '1.4+')"
      ok "libpipewire-0.3 $pw_ver (>= 1.4.0 required)"
    else
      local pw_ver_bad
      pw_ver_bad="$(pkg-config --modversion libpipewire-0.3 2>/dev/null || printf 'missing')"
      fail "libpipewire-0.3 >= 1.4.0 required (found: $pw_ver_bad; install/upgrade Arch package 'pipewire')"
      add_missing_pkg "pipewire"
    fi

    if pkg-config --exists libspa-0.2 2>/dev/null; then
      ok "libspa-0.2 found"
    else
      fail "libspa-0.2 not found (install Arch package 'pipewire')"
      add_missing_pkg "pipewire"
    fi

    # D-Bus (required by libdbus-sys via cpal realtime-dbus / audio_thread_priority)
    if pkg-config --exists dbus-1 2>/dev/null; then
      ok "dbus-1 found (required by realtime audio thread priority)"
    else
      fail "dbus-1 not found (install Arch package 'dbus')"
      add_missing_pkg "dbus"
    fi

    # ALSA
    if pkg-config --exists alsa 2>/dev/null; then
      ok "alsa development library found"
    else
      fail "alsa pkg-config library not found (install Arch package 'alsa-lib')"
      add_missing_pkg "alsa-lib"
    fi

    # PipeWire / SPA plugin modules (needed at runtime and by editbay-install pack)
    local pw_libdir
    pw_libdir="$(pkg-config --variable=libdir libpipewire-0.3 2>/dev/null || true)"
    if [ -n "$pw_libdir" ]; then
      local mod missing_mods=()
      for mod in rt protocol-native client-node client-device adapter metadata session-manager; do
        if [ ! -f "$pw_libdir/pipewire-0.3/libpipewire-module-${mod}.so" ]; then
          missing_mods+=("libpipewire-module-${mod}.so")
        fi
      done
      for mod in audioconvert support videoconvert; do
        if [ ! -f "$pw_libdir/spa-0.2/${mod}/libspa-${mod}.so" ]; then
          missing_mods+=("libspa-${mod}.so")
        fi
      done
      if [ "${#missing_mods[@]}" -eq 0 ]; then
        ok "PipeWire and SPA runtime modules present under $pw_libdir"
      else
        warn "Missing PipeWire/SPA modules under $pw_libdir: ${missing_mods[*]} (needed for playback and bundle packing)"
        add_missing_pkg "pipewire"
      fi
    fi
  else
    fail "pkg-config not found (required to locate FFmpeg, PipeWire, SPA, D-Bus, and ALSA)"
    add_missing_pkg "pkgconf"
    add_missing_pkg "ffmpeg"
    add_missing_pkg "pipewire"
    add_missing_pkg "dbus"
    add_missing_pkg "alsa-lib"
  fi

  # FFmpeg / ffprobe CLIs (used by codec fixtures and independent verification)
  if command -v ffmpeg >/dev/null 2>&1 && command -v ffprobe >/dev/null 2>&1; then
    ok "ffmpeg and ffprobe CLIs found"
  else
    fail "ffmpeg and/or ffprobe CLI not found (required for codec tests and verification)"
    add_missing_pkg "ffmpeg"
  fi

  # PipeWire client.conf (required by editbay-install pack)
  if [ -r /usr/share/pipewire/client.conf ]; then
    ok "PipeWire client.conf readable (/usr/share/pipewire/client.conf)"
  else
    warn "/usr/share/pipewire/client.conf not readable (required by editbay-install pack)"
    add_missing_pkg "pipewire"
  fi

  # Title font (O(1) direct path checks; optional fc-match fallback)
  if [ -n "${EDITBAY_TITLE_FONT-}" ] && [ -r "${EDITBAY_TITLE_FONT}" ]; then
    ok "Title font available via EDITBAY_TITLE_FONT (${EDITBAY_TITLE_FONT})"
  elif [ -r "$REPO_ROOT/assets/liberation/LiberationSans-Regular.ttf" ]; then
    ok "Title font available in repo assets ($REPO_ROOT/assets/liberation/LiberationSans-Regular.ttf)"
  elif [ -r /usr/share/fonts/liberation/LiberationSans-Regular.ttf ]; then
    ok "Title font available (/usr/share/fonts/liberation/LiberationSans-Regular.ttf)"
  elif command -v fc-match >/dev/null 2>&1 && fc-match -f '%{file}\n' 'Liberation Sans' 2>/dev/null | grep -qi 'liberation'; then
    ok "Liberation Sans font resolved via fontconfig (set EDITBAY_TITLE_FONT if non-standard path)"
  else
    warn "LiberationSans-Regular.ttf not found (install Arch package 'ttf-liberation' or set EDITBAY_TITLE_FONT)"
    add_missing_pkg "ttf-liberation"
  fi

  # Runtime GPU / Vulkan / Display / Audio service / Portal (non-fatal warnings for headless hosts)
  if compgen -G "/usr/share/vulkan/icd.d/*.json" >/dev/null 2>&1 && compgen -G "/dev/dri/renderD*" >/dev/null 2>&1; then
    ok "Vulkan ICD and DRM render node detected"
  else
    warn "Vulkan ICD (/usr/share/vulkan/icd.d/*.json) or /dev/dri/renderD* missing (required for GPU studio preview; install vulkan-icd-loader + vendor driver)"
    add_missing_pkg "vulkan-icd-loader"
  fi

  if [ -n "${WAYLAND_DISPLAY-}" ] || [ -n "${DISPLAY-}" ]; then
    ok "Graphical display session detected (${WAYLAND_DISPLAY:+Wayland}${DISPLAY:+${WAYLAND_DISPLAY:+/}X11})"
  else
    warn "No WAYLAND_DISPLAY or DISPLAY set (GUI studio requires Wayland or X11; CLI commands still work headless)"
  fi

  if [ -x /usr/lib/xdg-desktop-portal ] || command -v xdg-desktop-portal >/dev/null 2>&1; then
    ok "xdg-desktop-portal available (native file dialogs)"
  else
    warn "xdg-desktop-portal not found (needed for native Open/Save/Export file choosers)"
    add_missing_pkg "xdg-desktop-portal"
  fi

  if command -v systemctl >/dev/null 2>&1; then
    if systemctl --user is-active --quiet pipewire 2>/dev/null; then
      ok "PipeWire user service is active"
    else
      warn "PipeWire user service is not active (needed for realtime audio playback; run: systemctl --user start pipewire)"
    fi
  fi

  # Optional bundle-packing host checks (O(1))
  if command -v pacman >/dev/null 2>&1 && command -v ldd >/dev/null 2>&1 && { [ -d /usr/share/licenses/spdx ] || [ -d /usr/share/licenses/common ]; }; then
    ok "Bundle-packing tools present (pacman, ldd, shared license texts)"
  else
    warn "Optional editbay-install pack dependencies incomplete (needs Arch pacman, ldd, and /usr/share/licenses/{spdx,common})"
  fi
}

is_safe_owned_dir() {
  local dir="$1"
  [ -d "$dir" ] && [ ! -L "$dir" ] || return 1
  local owner mode
  owner="$(stat -c '%u' -- "$dir" 2>/dev/null)" || return 1
  mode="$(stat -c '%a' -- "$dir" 2>/dev/null)" || return 1
  [ "$owner" = "$(id -u)" ] || return 1
  if [ $(( (8#$mode) & 8#0022 )) -ne 0 ]; then
    return 1
  fi
  return 0
}

is_safe_owned_executable() {
  local file="$1"
  local root_dir="$2"
  [ -f "$file" ] && [ ! -L "$file" ] && [ -x "$file" ] || return 1
  local real
  real="$(readlink -f -- "$file" 2>/dev/null)" || return 1
  case "$real" in
    "$root_dir"/*) ;;
    *) return 1 ;;
  esac
  local owner mode
  owner="$(stat -c '%u' -- "$real" 2>/dev/null)" || return 1
  mode="$(stat -c '%a' -- "$real" 2>/dev/null)" || return 1
  [ "$owner" = "$(id -u)" ] || return 1
  # Reject group- or world-writable files (octal 0022)
  if [ $(( (8#$mode) & 8#0022 )) -ne 0 ]; then
    return 1
  fi
  return 0
}

check_installed_bundle() {
  printf '\n== Installed Bundle (%s) ==\n' "$PREFIX"

  # Strictly zero-write: never create $PREFIX
  if [ ! -d "$PREFIX" ]; then
    if [ "$MODE" = "installed" ]; then
      fail "Install prefix not found: $PREFIX (install a bundle with editbay-install install or pass --prefix <DIR>)"
    else
      info "No installed bundle at $PREFIX (normal before running editbay-install install)"
    fi
    return 0
  fi

  local prefix_canon current_link current_real versions_root confined=1
  prefix_canon="$(readlink -f -- "$PREFIX" 2>/dev/null)" || {
    fail "Could not resolve install prefix: $PREFIX (check path or pass --prefix <DIR>)"
    return 0
  }
  versions_root="$prefix_canon/versions"

  if ! is_safe_owned_dir "$prefix_canon" || ! is_safe_owned_dir "$versions_root"; then
    fail "Prefix directories have unsafe ownership or permissions ($prefix_canon / $versions_root; expected user-owned, non-group/world-writable)"
    confined=0
  fi

  if [ ! -L "$prefix_canon/current" ]; then
    fail "Missing or non-symlink version selector: $prefix_canon/current (reinstall via editbay-install install)"
    confined=0
  else
    local link_owner
    link_owner="$(stat -c '%u' -- "$prefix_canon/current" 2>/dev/null || true)"
    if [ "$link_owner" != "$(id -u)" ]; then
      fail "Version selector symlink is not owned by current user: $prefix_canon/current"
      confined=0
    fi
    current_link="$(readlink -- "$prefix_canon/current" 2>/dev/null || true)"
    current_real="$(readlink -f -- "$prefix_canon/current" 2>/dev/null || true)"
    case "$current_real" in
      "$versions_root"/*)
        if [ -d "$current_real" ] && [ "$(dirname -- "$current_real")" = "$versions_root" ]; then
          if is_safe_owned_dir "$current_real" && is_safe_owned_dir "$current_real/bin"; then
            ok "Version selector confined under versions/ ($current_link)"
          else
            fail "Version directory or bin/ has unsafe ownership/permissions ($current_real; reinstall via editbay-install install)"
            confined=0
          fi
        else
          fail "Version selector target is not a direct child directory of $versions_root: $current_real (reinstall or run editbay-install rollback)"
          confined=0
        fi
        ;;
      *)
        fail "Version selector escapes $versions_root ($current_link -> ${current_real:-unresolved}; reinstall via editbay-install install)"
        confined=0
        ;;
    esac
  fi

  if [ "$confined" -eq 1 ]; then
    if is_safe_owned_executable "$current_real/bin/editbay" "$current_real"; then
      ok "Bundled launcher executable present ($current_real/bin/editbay)"
    else
      fail "Bundled launcher missing, escaped, or unsafe permissions ($current_real/bin/editbay; reinstall or rollback)"
      confined=0
    fi

    if is_safe_owned_executable "$current_real/bin/editbay-install" "$current_real"; then
      ok "Bundled installer executable present ($current_real/bin/editbay-install)"
    else
      fail "Bundled installer missing, escaped, or unsafe permissions ($current_real/bin/editbay-install; reinstall or rollback)"
      confined=0
    fi

    if [ -f "$current_real/manifest.json" ] && [ ! -L "$current_real/manifest.json" ] && [ -r "$current_real/manifest.json" ]; then
      ok "Release manifest readable ($current_real/manifest.json)"
    else
      fail "Release manifest missing or unreadable ($current_real/manifest.json; reinstall or rollback)"
      confined=0
    fi
  fi

  # Desktop / PATH integration checks (read-only)
  if [ -n "${HOME:-}" ]; then
    local local_bin="${HOME%/}/.local/bin"
    local xdg_data="${XDG_DATA_HOME:-${HOME%/}/.local/share}"
    local expected_link="${prefix_canon}/current/bin/editbay"
    if [ -L "$local_bin/editbay" ]; then
      local actual_link
      actual_link="$(readlink -- "$local_bin/editbay" 2>/dev/null || true)"
      if [ ! -e "$local_bin/editbay" ]; then
        warn "User launcher symlink is dangling ($local_bin/editbay -> $actual_link; run: scripts/desktop-setup.sh --prefix \"$PREFIX\" --force)"
      elif [ "$actual_link" != "$expected_link" ]; then
        warn "User launcher symlink points to $actual_link instead of $expected_link (run: scripts/desktop-setup.sh --prefix \"$PREFIX\" --force)"
      else
        ok "User launcher symlink present ($local_bin/editbay -> $actual_link)"
      fi
    else
      warn "User launcher symlink missing at $local_bin/editbay (run: scripts/desktop-setup.sh --prefix \"$PREFIX\")"
    fi

    case ":${PATH:-}:" in
      *":$local_bin:"*)
        ok "$local_bin is on PATH"
        ;;
      *)
        warn "$local_bin is not on PATH (add: export PATH=\"\$HOME/.local/bin:\$PATH\")"
        ;;
    esac

    if [ -f "$xdg_data/applications/editbay.desktop" ]; then
      ok "Desktop entry present ($xdg_data/applications/editbay.desktop)"
    else
      warn "Desktop entry missing at $xdg_data/applications/editbay.desktop (run: scripts/desktop-setup.sh --prefix \"$PREFIX\")"
    fi
  fi

  # Optional full SHA-256 verification via editbay-install verify
  if [ "$VERIFY_INSTALL" -eq 1 ]; then
    if [ "$confined" -ne 1 ]; then
      fail "Cannot run --verify-install: prefix structural confinement checks failed"
    elif [ ! -w "$prefix_canon" ]; then
      warn "Prefix $prefix_canon is read-only; skipping editbay-install verify (requires write access for .install.lock)"
    else
      local verify_out
      if verify_out="$("$current_real/bin/editbay-install" verify "$prefix_canon" 2>&1)"; then
        ok "editbay-install verify passed ($verify_out)"
      else
        fail "editbay-install verify failed: $verify_out (reinstall a verified bundle or run editbay-install rollback \"$prefix_canon\")"
      fi
    fi
  else
    skip "Full SHA-256 bundle check skipped in default zero-write mode (pass --verify-install to run editbay-install verify; acquires .install.lock and hashes ~229 MB)"
  fi
}

check_host
if [ "$MODE" = "source" ] || [ "$MODE" = "all" ]; then
  check_source_prereqs
fi
if [ "$MODE" = "installed" ] || [ "$MODE" = "all" ]; then
  check_installed_bundle
fi

printf '\n== Summary ==\n'
if [ "${#MISSING_PKGS[@]}" -gt 0 ]; then
  printf 'Arch/Omarchy install command for missing packages:\n'
  printf '  sudo pacman -S --needed %s\n' "${MISSING_PKGS[*]}"
fi

if [ "$FAIL_COUNT" -eq 0 ]; then
  ok "Preflight complete: 0 failures, $WARN_COUNT warning(s)"
  exit 0
else
  fail "Preflight complete: $FAIL_COUNT failure(s), $WARN_COUNT warning(s)"
  exit 1
fi
