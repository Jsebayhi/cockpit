#!/bin/sh
# Cockpit Installer (POSIX sh)
# Installs or upgrades the static x86_64-unknown-linux-musl `cockpitd` binary.
set -eu

REPO="Jsebayhi/cockpit"
INSTALL_DIR="${COCKPIT_INSTALL_DIR:-${HOME}/.local/bin}"
TARGET="x86_64-unknown-linux-musl"

say() {
  printf '%s\n' "$*"
}

err() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || err "required command '$1' not found"
}

check_platform() {
  os="$(uname -s)"
  arch="$(uname -m)"
  if [ "$os" != "Linux" ]; then
    err "Cockpit currently supports Linux only (detected: $os)"
  fi
  if [ "$arch" != "x86_64" ] && [ "$arch" != "amd64" ]; then
    err "Prebuilt binaries currently support x86_64 only (detected: $arch)"
  fi
}

check_tmux() {
  if ! command -v tmux >/dev/null 2>&1; then
    err "tmux >= 3.2 is required. Install it first (e.g. 'sudo apt install tmux' or 'sudo pacman -S tmux')."
  fi
  tmux_raw="$(tmux -V 2>/dev/null || true)"
  ver="$(printf '%s' "$tmux_raw" | sed -n 's/^tmux \(next-\)\{0,1\}\([0-9][0-9]*\.[0-9][0-9]*\).*/\2/p')"
  if [ -z "$ver" ]; then
    err "could not parse tmux version from '$tmux_raw' (requires >= 3.2)"
  fi
  major="${ver%%.*}"
  minor="${ver#*.}"
  if [ "$major" -lt 3 ] || { [ "$major" -eq 3 ] && [ "$minor" -lt 2 ]; }; then
    err "tmux >= 3.2 is required (found: $tmux_raw)"
  fi
}

fetch_file() {
  url="$1"
  dest="$2"
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -o "$dest" "$url"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO "$dest" --https-only "$url"
  else
    err "either 'curl' or 'wget' is required"
  fi
}

validate_semver_tag() {
  raw="${1#v}"
  raw="${raw#V}"
  [ -n "$raw" ] || err "release version cannot be empty"
  major="${raw%%.*}"
  rest="${raw#*.}"
  [ "$rest" != "$raw" ] || err "invalid semver version '$1' (expected vMAJOR.MINOR.PATCH)"
  minor="${rest%%.*}"
  patch="${rest#*.}"
  [ "$patch" != "$rest" ] || err "invalid semver version '$1' (expected vMAJOR.MINOR.PATCH)"
  for seg in "$major" "$minor" "$patch"; do
    case "$seg" in
      ""|*[!0-9]*)
        err "invalid semver version '$1' (expected numeric vMAJOR.MINOR.PATCH)"
        ;;
    esac
  done
  printf 'v%s.%s.%s' "$major" "$minor" "$patch"
}

resolve_version() {
  if [ -n "${COCKPIT_VERSION:-}" ]; then
    validate_semver_tag "${COCKPIT_VERSION}"
    return 0
  fi

  if command -v curl >/dev/null 2>&1; then
    eff_url="$(curl -fsSLI --proto '=https' --tlsv1.2 -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest")"
  elif command -v wget >/dev/null 2>&1; then
    eff_url="$(wget --https-only --max-redirect=10 -S -O /dev/null "https://github.com/${REPO}/releases/latest" 2>&1 | sed -n 's/^[[:space:]]*[Ll][Oo][Cc][Aa][Tt][Ii][Oo][Nn]: //p' | tail -n 1 | tr -d '\r')"
  else
    err "either 'curl' or 'wget' is required"
  fi

  tag="${eff_url##*/}"
  validate_semver_tag "$tag"
}

verify_sha256() {
  sums_file="$1"
  archive_name="$2"
  archive_path="$3"

  expected="$(awk -v f="$archive_name" '$2 == f || $2 == ("*" f) { print $1; exit }' "$sums_file")"
  [ -n "$expected" ] || err "checksum entry for '$archive_name' not found in SHA256SUMS.txt"

  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$archive_path" | awk '{ print $1 }')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$archive_path" | awk '{ print $1 }')"
  else
    err "either 'sha256sum' or 'shasum' is required to verify download integrity"
  fi

  if [ "$actual" != "$expected" ]; then
    err "SHA-256 verification failed for $archive_name (expected $expected, got $actual)"
  fi
}

main() {
  check_platform
  need_cmd tar
  check_tmux

  TAG="$(resolve_version)"
  ARCHIVE="cockpitd-${TAG}-${TARGET}.tar.gz"
  BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"

  TMPDIR="$(mktemp -d)"
  trap 'rm -rf "$TMPDIR"' EXIT INT TERM

  say "==> Downloading Cockpit ${TAG} (${TARGET})..."
  fetch_file "${BASE_URL}/${ARCHIVE}" "${TMPDIR}/${ARCHIVE}"
  fetch_file "${BASE_URL}/SHA256SUMS.txt" "${TMPDIR}/SHA256SUMS.txt"

  say "==> Verifying SHA-256 checksum..."
  verify_sha256 "${TMPDIR}/SHA256SUMS.txt" "${ARCHIVE}" "${TMPDIR}/${ARCHIVE}"

  tar --no-same-owner --no-same-permissions -xzf "${TMPDIR}/${ARCHIVE}" -C "${TMPDIR}" cockpitd
  if [ ! -f "${TMPDIR}/cockpitd" ] || [ -L "${TMPDIR}/cockpitd" ]; then
    err "archive did not contain regular 'cockpitd' binary"
  fi

  mkdir -p "${INSTALL_DIR}"
  STAGED="$(mktemp "${INSTALL_DIR}/.cockpitd.new.XXXXXX")"
  cp "${TMPDIR}/cockpitd" "${STAGED}"
  chmod 0755 "${STAGED}"
  mv -f "${STAGED}" "${INSTALL_DIR}/cockpitd"

  say "==> Installed ${INSTALL_DIR}/cockpitd ($("${INSTALL_DIR}/cockpitd" --version))"

  if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
    if systemctl --user is-active --quiet cockpitd.service 2>/dev/null; then
      say "==> Restarting cockpitd.service (in-place upgrade; agent sessions stay alive)..."
      systemctl --user restart cockpitd.service
    fi
  elif pgrep -x cockpitd >/dev/null 2>&1; then
    say "Note: a foreground 'cockpitd' process is running; restart it to use ${TAG}."
  fi

  case ":${PATH}:" in
    *":${INSTALL_DIR}:"*) ;;
    *)
      say ""
      say "Add ${INSTALL_DIR} to your PATH:"
      say "  export PATH=\"${INSTALL_DIR}:\$PATH\""
      ;;
  esac

  say ""
  say "Next steps:"
  say "  1. ${INSTALL_DIR}/cockpitd doctor"
  say "  2. ${INSTALL_DIR}/cockpitd service install"
  say "  3. ${INSTALL_DIR}/cockpitd open"
}

main "$@"
