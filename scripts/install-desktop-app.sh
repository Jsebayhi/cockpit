#!/usr/bin/env bash
# Install or uninstall a dedicated Linux desktop launcher (`cockpit.desktop`)
# that opens Cockpit in a frameless app window (`--app=http://127.0.0.1:7000`).
set -euo pipefail

ACTION="${1:-install}"
COCKPIT_URL="${COCKPIT_URL:-http://127.0.0.1:7000}"

# Per XDG Base Directory Specification, ignore relative XDG_DATA_HOME values.
if [ -n "${XDG_DATA_HOME:-}" ] && [[ "${XDG_DATA_HOME}" == /* ]]; then
  DATA_HOME="${XDG_DATA_HOME}"
else
  DATA_HOME="${HOME}/.local/share"
fi

APP_DIR="${DATA_HOME}/applications"
ICON_DIR="${DATA_HOME}/icons/hicolor/scalable/apps"
DESKTOP_FILE="${APP_DIR}/cockpit.desktop"
ICON_FILE="${ICON_DIR}/cockpit.svg"

refresh_desktop_caches() {
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "${APP_DIR}" >/dev/null 2>&1 || true
  fi
  if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f "${DATA_HOME}/icons/hicolor" >/dev/null 2>&1 || true
  fi
}

if [ "${ACTION}" = "uninstall" ]; then
  rm -f "${DESKTOP_FILE}" "${ICON_FILE}"
  refresh_desktop_caches
  echo "==> Removed Cockpit desktop launcher (${DESKTOP_FILE})"
  exit 0
fi

if [ "${ACTION}" != "install" ]; then
  echo "Usage: $0 [install|uninstall]" >&2
  exit 2
fi

if ! [[ "${COCKPIT_URL}" =~ ^https?://[^[:space:][:cntrl:]]+$ ]]; then
  echo "error: COCKPIT_URL must be a valid http:// or https:// URL without whitespace or control chars." >&2
  exit 1
fi

detect_browser() {
  local cand
  for cand in google-chrome-stable google-chrome chromium chromium-browser brave-browser microsoft-edge; do
    if command -v "${cand}" >/dev/null 2>&1; then
      command -v "${cand}"
      return 0
    fi
  done
  return 1
}

BROWSER_BIN="${COCKPIT_BROWSER:-}"
if [ -z "${BROWSER_BIN}" ]; then
  if ! BROWSER_BIN="$(detect_browser)"; then
    echo "error: no Chromium-based browser found (google-chrome, chromium, brave-browser)." >&2
    echo "       Set COCKPIT_BROWSER=/path/to/browser and re-run." >&2
    exit 1
  fi
fi

if [[ "${BROWSER_BIN}" =~ [[:cntrl:]] ]] || [ ! -x "${BROWSER_BIN}" ]; then
  echo "error: COCKPIT_BROWSER ('${BROWSER_BIN}') must be an executable path without control chars." >&2
  exit 1
fi

escape_desktop_exec_arg() {
  local s="$1"
  s="${s//\\/\\\\}"
  s="${s//\"/\\\"}"
  s="${s//\$/\\\$}"
  s="${s//\`/\\\`}"
  s="${s//%/%%}"
  printf '"%s"' "${s}"
}

EXEC_BIN="$(escape_desktop_exec_arg "${BROWSER_BIN}")"
EXEC_APP="$(escape_desktop_exec_arg "--app=${COCKPIT_URL}")"

mkdir -p "${APP_DIR}" "${ICON_DIR}"

cat > "${ICON_FILE}" <<'EOF'
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 192 192">
  <rect width="192" height="192" rx="40" fill="#0d1117"/>
  <rect x="20" y="24" width="152" height="144" rx="18" fill="#161b22" stroke="#30363d" stroke-width="6"/>
  <path d="M52 72 L86 96 L52 120" fill="none" stroke="#388bfd" stroke-width="12" stroke-linecap="round" stroke-linejoin="round"/>
  <line x1="98" y1="120" x2="140" y2="120" stroke="#3fb950" stroke-width="12" stroke-linecap="round"/>
</svg>
EOF

cat > "${DESKTOP_FILE}" <<EOF
[Desktop Entry]
Version=1.0
Type=Application
Name=Cockpit
Comment=Lightweight Rust workspace for supervising CLI AI coding agents in tmux
Exec=${EXEC_BIN} ${EXEC_APP} --class=Cockpit
Icon=cockpit
Terminal=false
Categories=Development;Utility;
StartupWMClass=Cockpit
StartupNotify=true
EOF

chmod 0644 "${DESKTOP_FILE}" "${ICON_FILE}"
refresh_desktop_caches

echo "==> Installed Cockpit desktop app launcher:"
echo "    Desktop entry: ${DESKTOP_FILE}"
echo "    Browser:       ${BROWSER_BIN}"
echo "    URL:           ${COCKPIT_URL}"
