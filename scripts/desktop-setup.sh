#!/usr/bin/env bash
set -euo pipefail

# EditBay user-space PATH and Freedesktop XDG desktop/MIME integration setup.
# Writes strictly under $HOME/.local/bin and ${XDG_DATA_HOME:-$HOME/.local/share}.
# Never requires sudo and never modifies the install prefix, versions/, or user projects.

SCRIPT_NAME="desktop-setup.sh"
PREFIX=""
PREFIX_GIVEN=0
DRY_RUN=0
UNINSTALL=0
FORCE=0
SKIP_VERIFY=0

DESKTOP_MARKER="# Managed by EditBay desktop-setup.sh"
MIME_MARKER="<!-- Managed by EditBay desktop-setup.sh -->"

usage() {
  cat <<'EOF'
Usage: desktop-setup.sh [OPTIONS]

Link an installed EditBay bundle into $HOME/.local/bin and install user-space
XDG desktop (.desktop) and MIME (.editbay) entries.

Options:
  --prefix <DIR>   Install prefix created by editbay-install
                   (default: $HOME/.local/opt/editbay)
  --dry-run        Print planned actions without writing files or running verify
  --uninstall      Remove EditBay-managed symlinks and desktop/MIME entries
                   (preserves the install prefix, versions, projects, and recovery)
  --force          Replace unmanaged existing files (never removes directories,
                   and --uninstall never deletes regular files in ~/.local/bin)
  --skip-verify    Skip editbay-install verify during install (structural and
                   ownership checks still run; prints a warning to stderr)
  -h, --help       Show this help message and exit 0

Exit codes:
  0  Success (or --help)
  1  Verification, confinement, permission, or file-conflict error
  2  Invalid command-line arguments
EOF
}

die_usage() {
  printf '%s: %s\n' "$SCRIPT_NAME" "$1" >&2
  printf "Run '%s --help' for usage.\n" "$SCRIPT_NAME" >&2
  exit 2
}

die_err() {
  printf '%s: %s\n' "$SCRIPT_NAME" "$1" >&2
  exit 1
}

ok()   { printf '[OK]   %s\n' "$1"; }
warn() { printf '[WARN] %s\n' "$1" >&2; }
info() { printf '[INFO] %s\n' "$1"; }
dry()  { printf '[DRY-RUN] %s\n' "$1"; }

reject_control_chars() {
  local label="$1"
  local value="$2"
  local on_err="${3:-err}"
  if [ -z "$value" ]; then
    if [ "$on_err" = "usage" ]; then
      die_usage "$label must not be empty"
    fi
    die_err "$label must not be empty"
  fi
  local has_cntrl=0
  case "$value" in
    *$'\n'*) has_cntrl=1 ;;
  esac
  if [ "$has_cntrl" -eq 0 ] && LC_ALL=C grep -q '[[:cntrl:]]' <<<"$value"; then
    has_cntrl=1
  fi
  if [ "$has_cntrl" -eq 1 ]; then
    if [ "$on_err" = "usage" ]; then
      die_usage "$label contains forbidden control characters"
    fi
    die_err "$label contains forbidden control characters"
  fi
}

require_absolute_path() {
  local label="$1"
  local value="$2"
  case "$value" in
    /*) ;;
    *) die_err "$label must be an absolute path: $value" ;;
  esac
}

# Parse CLI arguments
while [ "$#" -gt 0 ]; do
  case "$1" in
    -h|--help)
      usage
      exit 0
      ;;
    --prefix)
      [ "$#" -ge 2 ] || die_usage "missing value for --prefix"
      PREFIX="$2"
      PREFIX_GIVEN=1
      shift 2
      ;;
    --prefix=*)
      PREFIX="${1#--prefix=}"
      PREFIX_GIVEN=1
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --uninstall)
      UNINSTALL=1
      shift
      ;;
    --force)
      FORCE=1
      shift
      ;;
    --skip-verify)
      SKIP_VERIFY=1
      shift
      ;;
    *)
      die_usage "unknown option: $1"
      ;;
  esac
done

# Strictly unprivileged execution
if [ "${EUID:-$(id -u)}" -eq 0 ]; then
  die_err "refuse to run as root; run as your normal user account without sudo"
fi

reject_control_chars "HOME" "${HOME:-}" err
require_absolute_path "HOME" "$HOME"
XDG_DATA="${XDG_DATA_HOME:-${HOME%/}/.local/share}"
reject_control_chars "XDG_DATA_HOME" "$XDG_DATA" err
require_absolute_path "XDG_DATA_HOME" "$XDG_DATA"

if [ "$PREFIX_GIVEN" -eq 1 ]; then
  reject_control_chars "--prefix" "$PREFIX" usage
else
  PREFIX="${HOME%/}/.local/opt/editbay"
fi

LOCAL_BIN="${HOME%/}/.local/bin"
APP_DIR="${XDG_DATA%/}/applications"
MIME_DIR="${XDG_DATA%/}/mime"
MIME_PKG_DIR="${MIME_DIR}/packages"

LINK_EDITBAY="${LOCAL_BIN}/editbay"
LINK_INSTALL="${LOCAL_BIN}/editbay-install"
DESKTOP_FILE="${APP_DIR}/editbay.desktop"
MIME_FILE="${MIME_PKG_DIR}/editbay.xml"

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

# Escape an executable path for a Freedesktop Desktop Entry Exec= key.
# Two-layer encoding per Desktop Entry Spec:
#   1) Exec argument quoting/escaping inside double quotes (\, ", `, $)
#   2) Desktop Entry string-value backslash escaping (\ -> \\)
#   3) Field code percent escaping (% -> %%)
escape_desktop_exec_path() {
  local raw="$1"
  local out=""
  local i ch len=${#raw}
  local needs_quote=0

  for (( i = 0; i < len; i++ )); do
    ch="${raw:i:1}"
    case "$ch" in
      ' '|'"'|"'"|'`'|'$'|'\'|'&'|';'|'|'|'<'|'>'|'~'|'*'|'?'|'#'|'('|')'|'=')
        needs_quote=1
        break
        ;;
    esac
  done

  for (( i = 0; i < len; i++ )); do
    ch="${raw:i:1}"
    case "$ch" in
      '%')
        out+='%%'
        ;;
      '\')
        out+='\\\\'
        ;;
      '"'|'`'|'$')
        out+='\\'"$ch"
        ;;
      *)
        out+="$ch"
        ;;
    esac
  done

  if [ "$needs_quote" -eq 1 ]; then
    printf '"%s"' "$out"
  else
    printf '%s' "$out"
  fi
}

refresh_xdg_caches() {
  if [ "$DRY_RUN" -eq 1 ]; then
    return 0
  fi
  if command -v update-desktop-database >/dev/null 2>&1 && [ -d "$APP_DIR" ]; then
    update-desktop-database -q "$APP_DIR" 2>/dev/null || true
    ok "Updated user desktop database ($APP_DIR)"
  fi
  if command -v update-mime-database >/dev/null 2>&1 && [ -d "$MIME_DIR" ]; then
    update-mime-database "$MIME_DIR" >/dev/null 2>&1 || true
    ok "Updated user MIME database ($MIME_DIR)"
  fi
}

check_symlink_slot() {
  local dest="$1"
  local target="$2"
  if [ -d "$dest" ] && [ ! -L "$dest" ]; then
    die_err "refusing to replace directory at $dest"
  fi
  if [ -L "$dest" ]; then
    local existing_target
    existing_target="$(readlink -- "$dest" 2>/dev/null || true)"
    if [ "$existing_target" != "$target" ] && [ "$FORCE" -ne 1 ]; then
      die_err "existing symlink $dest points to '$existing_target' (not '$target'); re-run with --force to replace"
    fi
  elif [ -e "$dest" ]; then
    if [ "$FORCE" -ne 1 ]; then
      die_err "existing non-symlink file at $dest; re-run with --force to replace"
    fi
  fi
}

check_managed_file_slot() {
  local dest="$1"
  local marker="$2"
  if [ -d "$dest" ] && [ ! -L "$dest" ]; then
    die_err "refusing to replace directory at $dest"
  fi
  if [ -L "$dest" ]; then
    if [ "$FORCE" -ne 1 ]; then
      die_err "existing symlink at $dest; re-run with --force to replace"
    fi
  elif [ -f "$dest" ]; then
    if ! grep -Fq -- "$marker" "$dest" 2>/dev/null && [ "$FORCE" -ne 1 ]; then
      die_err "existing unmanaged file at $dest (missing EditBay marker); re-run with --force to replace"
    fi
  elif [ -e "$dest" ]; then
    die_err "refusing to replace special file at $dest"
  fi
}

install_symlink() {
  local dest="$1"
  local target="$2"
  local label="$3"

  check_symlink_slot "$dest" "$target"

  if [ -L "$dest" ]; then
    local existing_target
    existing_target="$(readlink -- "$dest" 2>/dev/null || true)"
    if [ "$existing_target" = "$target" ]; then
      if [ "$DRY_RUN" -eq 1 ]; then
        dry "Symlink already up to date: $dest -> $target"
      else
        ok "Symlink already up to date: $dest -> $target"
      fi
      return 0
    fi
  fi

  if [ "$DRY_RUN" -eq 1 ]; then
    dry "Would link $label: $dest -> $target"
    return 0
  fi

  mkdir -p -- "$LOCAL_BIN"
  local tmp_link
  tmp_link="$(mktemp -u "${LOCAL_BIN}/.${label}.XXXXXX")"
  ln -s -- "$target" "$tmp_link"
  if ! mv -Tf -- "$tmp_link" "$dest"; then
    rm -f -- "$tmp_link"
    die_err "failed to atomically replace $dest"
  fi
  ok "Linked $label: $dest -> $target"
}

write_managed_file() {
  local dest="$1"
  local dir="$2"
  local marker="$3"
  local content="$4"
  local label="$5"

  check_managed_file_slot "$dest" "$marker"

  if [ "$DRY_RUN" -eq 1 ]; then
    dry "Would write $label: $dest"
    return 0
  fi

  mkdir -p -- "$dir"
  local tmp_file
  tmp_file="$(mktemp "${dir}/.editbay-tmp.XXXXXX")"
  printf '%s\n' "$content" > "$tmp_file"
  chmod 0644 -- "$tmp_file"
  if ! mv -Tf -- "$tmp_file" "$dest"; then
    rm -f -- "$tmp_file"
    die_err "failed to atomically install $dest"
  fi
  ok "Installed $label: $dest"
}

do_install() {
  if [ ! -d "$PREFIX" ]; then
    die_err "install prefix not found: $PREFIX (install a bundle first with 'editbay-install install <BUNDLE> \"$PREFIX\" <MANIFEST_SHA256>' or pass --prefix <DIR>)"
  fi

  local prefix_canon versions_root current_real link_owner
  prefix_canon="$(CDPATH= cd -- "$PREFIX" && pwd -P)" || die_err "cannot resolve prefix: $PREFIX"
  reject_control_chars "resolved --prefix" "$prefix_canon" err
  versions_root="${prefix_canon}/versions"

  if ! is_safe_owned_dir "$prefix_canon" || ! is_safe_owned_dir "$versions_root"; then
    die_err "prefix directories must be user-owned and non-group/world-writable: ${prefix_canon} / ${versions_root}"
  fi

  if [ ! -L "${prefix_canon}/current" ]; then
    die_err "missing or non-symlink version selector: ${prefix_canon}/current (re-install bundle via editbay-install install)"
  fi
  link_owner="$(stat -c '%u' -- "${prefix_canon}/current" 2>/dev/null || true)"
  if [ "$link_owner" != "$(id -u)" ]; then
    die_err "version selector symlink is not owned by current user: ${prefix_canon}/current"
  fi
  current_real="$(readlink -f -- "${prefix_canon}/current" 2>/dev/null || true)"
  case "$current_real" in
    "${versions_root}"/*)
      if [ ! -d "$current_real" ] || [ "$(dirname -- "$current_real")" != "$versions_root" ]; then
        die_err "version selector escapes ${versions_root}: ${current_real}"
      fi
      ;;
    *)
      die_err "version selector escapes ${versions_root}: ${current_real:-unresolved}"
      ;;
  esac

  if ! is_safe_owned_dir "$current_real" || ! is_safe_owned_dir "${current_real}/bin"; then
    die_err "version directory or bin/ has unsafe ownership or permissions: ${current_real}"
  fi
  if ! is_safe_owned_executable "${current_real}/bin/editbay" "$current_real"; then
    die_err "missing, escaped, or unsafe executable: ${current_real}/bin/editbay"
  fi
  if ! is_safe_owned_executable "${current_real}/bin/editbay-install" "$current_real"; then
    die_err "missing, escaped, or unsafe executable: ${current_real}/bin/editbay-install"
  fi

  if [ "$DRY_RUN" -eq 1 ]; then
    dry "Would verify bundle integrity via: ${current_real}/bin/editbay-install verify \"${prefix_canon}\" (skipped in --dry-run)"
  elif [ "$SKIP_VERIFY" -eq 1 ]; then
    warn "Skipping SHA-256 verification (--skip-verify); structural and ownership checks passed"
  else
    if [ ! -w "$prefix_canon" ]; then
      die_err "prefix ${prefix_canon} is not writable for editbay-install verify (.install.lock); fix permissions or pass --skip-verify"
    fi
    local verify_out
    if ! verify_out="$("${current_real}/bin/editbay-install" verify "$prefix_canon" 2>&1)"; then
      die_err "bundle verification failed: ${verify_out} (re-install a valid bundle or run editbay-install rollback \"${prefix_canon}\")"
    fi
    ok "Verified installed bundle: $verify_out"
  fi

  # Pre-check all four destination slots before mutating any file
  check_symlink_slot "$LINK_EDITBAY" "${prefix_canon}/current/bin/editbay"
  check_symlink_slot "$LINK_INSTALL" "${prefix_canon}/current/bin/editbay-install"
  check_managed_file_slot "$DESKTOP_FILE" "$DESKTOP_MARKER"
  check_managed_file_slot "$MIME_FILE" "$MIME_MARKER"

  # Pin symlinks strictly through $prefix_canon/current/bin/* so updates and rollbacks work automatically
  install_symlink "$LINK_EDITBAY" "${prefix_canon}/current/bin/editbay" "editbay"
  install_symlink "$LINK_INSTALL" "${prefix_canon}/current/bin/editbay-install" "editbay-install"

  local exec_escaped desktop_content mime_content
  exec_escaped="$(escape_desktop_exec_path "$LINK_EDITBAY")"
  desktop_content="${DESKTOP_MARKER}
[Desktop Entry]
Type=Application
Name=EditBay
GenericName=Video Editor
Comment=Native video, audio, and title editor
Exec=${exec_escaped} %F
Icon=video-x-generic
Terminal=false
Categories=AudioVideo;Video;AudioVideoEditing;
Keywords=edit;video;audio;nle;timeline;cut;
MimeType=application/x-editbay;
StartupWMClass=editbay"

  mime_content="<?xml version=\"1.0\" encoding=\"UTF-8\"?>
${MIME_MARKER}
<mime-info xmlns=\"http://www.freedesktop.org/standards/shared-mime-info\">
  <mime-type type=\"application/x-editbay\">
    <comment>EditBay project</comment>
    <glob pattern=\"*.editbay\"/>
  </mime-type>
</mime-info>"

  write_managed_file "$DESKTOP_FILE" "$APP_DIR" "$DESKTOP_MARKER" "$desktop_content" "desktop entry"
  write_managed_file "$MIME_FILE" "$MIME_PKG_DIR" "$MIME_MARKER" "$mime_content" "MIME definition"
  refresh_xdg_caches

  case ":${PATH:-}:" in
    *":${LOCAL_BIN}:"*)
      if [ "$DRY_RUN" -eq 0 ]; then
        ok "Setup complete. Verify with: editbay --version"
      fi
      ;;
    *)
      info "${LOCAL_BIN} is not in your current PATH."
      info "Add it to your shell profile: export PATH=\"\$HOME/.local/bin:\$PATH\""
      info "Then verify with: editbay --version"
      ;;
  esac
}

check_uninstall_symlink() {
  local path="$1"
  local bin_name="$2"
  local expected_prefix="$3"
  local expected_canon="$4"

  if [ -d "$path" ] && [ ! -L "$path" ]; then
    die_err "refusing to remove directory at $path"
  fi
  if [ ! -L "$path" ]; then
    if [ -e "$path" ]; then
      die_err "refusing to remove non-symlink file at $path (remove manually if intended)"
    fi
    return 0
  fi

  local target expected_raw expected_resolved=""
  target="$(readlink -- "$path" 2>/dev/null || true)"
  expected_raw="${expected_prefix%/}/current/bin/${bin_name}"
  if [ -n "$expected_canon" ]; then
    expected_resolved="${expected_canon%/}/current/bin/${bin_name}"
  fi

  if [ "$target" != "$expected_raw" ] && { [ -z "$expected_resolved" ] || [ "$target" != "$expected_resolved" ]; }; then
    if [ "$FORCE" -ne 1 ]; then
      die_err "symlink $path points to '$target' (outside prefix '${expected_prefix}'); re-run with --force to remove"
    fi
  fi
}

check_uninstall_file() {
  local path="$1"
  local marker="$2"
  local label="$3"

  if [ -d "$path" ] && [ ! -L "$path" ]; then
    die_err "refusing to remove directory at $path"
  fi
  if [ ! -e "$path" ] && [ ! -L "$path" ]; then
    return 0
  fi
  if [ -L "$path" ]; then
    if [ "$FORCE" -ne 1 ]; then
      die_err "refusing to remove symlink at $path without --force"
    fi
  elif [ -f "$path" ]; then
    if ! grep -Fq -- "$marker" "$path" 2>/dev/null && [ "$FORCE" -ne 1 ]; then
      die_err "refusing to remove unmanaged $label at $path (missing EditBay marker); re-run with --force if intended"
    fi
  else
    die_err "refusing to remove special file at $path"
  fi
}

remove_managed_symlink() {
  local path="$1"
  local bin_name="$2"
  local expected_prefix="$3"
  local expected_canon="$4"

  check_uninstall_symlink "$path" "$bin_name" "$expected_prefix" "$expected_canon"
  if [ ! -L "$path" ]; then
    info "Not present (already removed): $path"
    return 0
  fi

  local target
  target="$(readlink -- "$path" 2>/dev/null || true)"
  if [ "$DRY_RUN" -eq 1 ]; then
    dry "Would remove symlink: $path -> $target"
  else
    rm -f -- "$path"
    ok "Removed symlink: $path"
  fi
}

remove_managed_file() {
  local path="$1"
  local marker="$2"
  local label="$3"

  check_uninstall_file "$path" "$marker" "$label"
  if [ ! -e "$path" ] && [ ! -L "$path" ]; then
    info "Not present (already removed): $path"
    return 0
  fi

  if [ "$DRY_RUN" -eq 1 ]; then
    dry "Would remove $label: $path"
  else
    rm -f -- "$path"
    ok "Removed $label: $path"
  fi
}

do_uninstall() {
  # Resolve prefix only if it still exists (supports cleaning up dangling symlinks without mkdir)
  local prefix_canon=""
  if [ -d "$PREFIX" ]; then
    prefix_canon="$(CDPATH= cd -- "$PREFIX" && pwd -P 2>/dev/null || true)"
  fi

  # Pre-check all four targets before deleting anything so conflicts never leave a partial uninstall
  check_uninstall_symlink "$LINK_EDITBAY" "editbay" "$PREFIX" "$prefix_canon"
  check_uninstall_symlink "$LINK_INSTALL" "editbay-install" "$PREFIX" "$prefix_canon"
  check_uninstall_file "$DESKTOP_FILE" "$DESKTOP_MARKER" "desktop entry"
  check_uninstall_file "$MIME_FILE" "$MIME_MARKER" "MIME definition"

  remove_managed_symlink "$LINK_EDITBAY" "editbay" "$PREFIX" "$prefix_canon"
  remove_managed_symlink "$LINK_INSTALL" "editbay-install" "$PREFIX" "$prefix_canon"
  remove_managed_file "$DESKTOP_FILE" "$DESKTOP_MARKER" "desktop entry"
  remove_managed_file "$MIME_FILE" "$MIME_MARKER" "MIME definition"
  refresh_xdg_caches

  if [ "$DRY_RUN" -eq 0 ]; then
    ok "Desktop integration removed (install prefix, versions, projects, and recovery were not modified)"
  fi
}

if [ "$UNINSTALL" -eq 1 ]; then
  do_uninstall
else
  do_install
fi
