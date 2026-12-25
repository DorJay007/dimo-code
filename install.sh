#!/bin/sh
set -eu

REPO="DorJay007/dimo-code"
BIN_NAME="dimo-code"
VERSION="${DIMO_VERSION:-}"
INSTALL_DIR="${DIMO_INSTALL_DIR:-$HOME/.local/bin}"
DOWNLOAD_BASE_URL="${DIMO_DOWNLOAD_BASE_URL:-}"
UNINSTALL=0
TMP_DIR=""

usage() {
  cat <<'EOF'
Dimo Code Installer (macOS / Linux)

Usage:
  curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh
  curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh -s -- [OPTIONS]

Options:
  --version <tag>   Install a specific release tag (e.g. v2.0.0) or "latest"
  --dir <path>      Install directory (default: ~/.local/bin)
  --uninstall       Remove dimo-code from the install directory
  -h, --help        Show this help message

Environment variables:
  DIMO_VERSION             Same as --version
  DIMO_INSTALL_DIR         Same as --dir
  DIMO_DOWNLOAD_BASE_URL   Override release download base URL (for offline/local testing)
EOF
}

log() {
  printf '%s\n' "$*"
}

err() {
  printf 'Error: %s\n' "$*" >&2
  exit 1
}

cleanup() {
  if [ -n "$TMP_DIR" ] && [ -d "$TMP_DIR" ]; then
    rm -rf "$TMP_DIR"
  fi
}

trap cleanup EXIT HUP INT TERM

while [ $# -gt 0 ]; do
  case "$1" in
    --version)
      [ $# -ge 2 ] || err "--version requires a value"
      VERSION="$2"
      shift 2
      ;;
    --version=*)
      VERSION="${1#--version=}"
      shift
      ;;
    --dir)
      [ $# -ge 2 ] || err "--dir requires a value"
      INSTALL_DIR="$2"
      shift 2
      ;;
    --dir=*)
      INSTALL_DIR="${1#--dir=}"
      shift
      ;;
    --uninstall)
      UNINSTALL=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      err "Unknown option: $1 (use --help for usage)"
      ;;
  esac
done

case "$INSTALL_DIR" in
  "~")
    INSTALL_DIR="$HOME"
    ;;
  "~/"*)
    INSTALL_DIR="${HOME}/${INSTALL_DIR#\~/}"
    ;;
esac

if [ "$INSTALL_DIR" != "/" ]; then
  INSTALL_DIR="${INSTALL_DIR%/}"
fi

INSTALL_PATH="${INSTALL_DIR}/${BIN_NAME}"

if [ "$UNINSTALL" -eq 1 ]; then
  if [ -e "$INSTALL_PATH" ] || [ -L "$INSTALL_PATH" ]; then
    rm -f "$INSTALL_PATH"
    log "Removed ${INSTALL_PATH}"
  else
    log "dimo-code is not installed at ${INSTALL_PATH}"
  fi
  exit 0
fi

OS="$(uname -s 2>/dev/null || printf 'unknown')"
ARCH="$(uname -m 2>/dev/null || printf 'unknown')"

if [ "$OS" = "Darwin" ] && [ "$ARCH" = "x86_64" ]; then
  if command -v sysctl >/dev/null 2>&1; then
    TRANSLATED="$(sysctl -n sysctl.proc_translated 2>/dev/null || printf '0')"
    if [ "$TRANSLATED" = "1" ]; then
      ARCH="arm64"
    fi
  fi
fi

case "$OS" in
  Darwin)
    case "$ARCH" in
      arm64|aarch64)
        TARGET="aarch64-apple-darwin"
        ;;
      x86_64)
        TARGET="x86_64-apple-darwin"
        ;;
      *)
        err "Unsupported macOS architecture: ${ARCH}. You can build from source via: cargo install --git https://github.com/${REPO} --bin ${BIN_NAME}"
        ;;
    esac
    ;;
  Linux)
    case "$ARCH" in
      x86_64|amd64)
        TARGET="x86_64-unknown-linux-gnu"
        ;;
      aarch64|arm64)
        TARGET="aarch64-unknown-linux-gnu"
        ;;
      *)
        err "Unsupported Linux architecture: ${ARCH}. You can build from source via: cargo install --git https://github.com/${REPO} --bin ${BIN_NAME}"
        ;;
    esac
    ;;
  *)
    err "Unsupported operating system: ${OS}. For Windows, use install.ps1; otherwise build via: cargo install --git https://github.com/${REPO} --bin ${BIN_NAME}"
    ;;
esac

ASSET_NAME="${BIN_NAME}-${TARGET}.tar.gz"

if [ -n "$DOWNLOAD_BASE_URL" ]; then
  BASE_URL="${DOWNLOAD_BASE_URL%/}"
elif [ -z "$VERSION" ] || [ "$VERSION" = "latest" ]; then
  BASE_URL="https://github.com/${REPO}/releases/latest/download"
else
  case "$VERSION" in
    v*) TAG="$VERSION" ;;
    *)  TAG="v${VERSION}" ;;
  esac
  BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"
fi

ARCHIVE_URL="${BASE_URL}/${ASSET_NAME}"
CHECKSUMS_URL="${BASE_URL}/checksums.txt"

download_file() {
  DL_URL="$1"
  DL_OUT="$2"
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL --retry 3 --connect-timeout 15 -o "$DL_OUT" "$DL_URL"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO "$DL_OUT" "$DL_URL"
  else
    err "Neither curl nor wget was found. Please install curl and try again."
  fi
}

sha256_file() {
  HASH_TARGET="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$HASH_TARGET" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$HASH_TARGET" | awk '{print tolower($1)}'
  elif command -v openssl >/dev/null 2>&1; then
    openssl dgst -sha256 "$HASH_TARGET" | awk '{print tolower($NF)}'
  else
    err "No SHA-256 tool found (need sha256sum, shasum, or openssl). Aborting install."
  fi
}

command -v tar >/dev/null 2>&1 || err "tar is required to extract ${ASSET_NAME}"

TMP_DIR="$(mktemp -d 2>/dev/null || mktemp -d -t dimo-code)"
ARCHIVE_FILE="${TMP_DIR}/${ASSET_NAME}"
CHECKSUMS_FILE="${TMP_DIR}/checksums.txt"
EXTRACT_DIR="${TMP_DIR}/extract"

log "Installing ${BIN_NAME} (${TARGET})..."
log "Downloading ${ARCHIVE_URL}"
download_file "$ARCHIVE_URL" "$ARCHIVE_FILE" || err "Failed to download ${ARCHIVE_URL}"

log "Downloading ${CHECKSUMS_URL}"
download_file "$CHECKSUMS_URL" "$CHECKSUMS_FILE" || err "Failed to download ${CHECKSUMS_URL}"

EXPECTED_SHA="$(awk -v target="$ASSET_NAME" '
  {
    sub(/\r$/, "")
    file = $2
    sub(/^\*/, "", file)
    sub(/^\.\//, "", file)
    if (file == target) {
      print tolower($1)
      exit
    }
  }
' "$CHECKSUMS_FILE")"

if [ -z "$EXPECTED_SHA" ] || ! printf '%s' "$EXPECTED_SHA" | grep -Eq '^[0-9a-f]{64}$'; then
  err "Could not find a valid SHA-256 checksum for ${ASSET_NAME} in checksums.txt. Refusing to install."
fi

ACTUAL_SHA="$(sha256_file "$ARCHIVE_FILE")"
if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
  err "SHA-256 checksum mismatch for ${ASSET_NAME} (expected ${EXPECTED_SHA}, got ${ACTUAL_SHA}). Refusing to install."
fi
log "SHA-256 verified: ${ACTUAL_SHA}"

mkdir -p "$EXTRACT_DIR"
tar -xzf "$ARCHIVE_FILE" -C "$EXTRACT_DIR"

BIN_SRC=""
if [ -f "${EXTRACT_DIR}/${BIN_NAME}" ]; then
  BIN_SRC="${EXTRACT_DIR}/${BIN_NAME}"
else
  BIN_SRC="$(find "$EXTRACT_DIR" -type f -name "$BIN_NAME" | head -n 1 || true)"
fi

[ -n "$BIN_SRC" ] && [ -f "$BIN_SRC" ] || err "Archive ${ASSET_NAME} did not contain ${BIN_NAME}"

mkdir -p "$INSTALL_DIR"
TMP_INSTALL_BIN="${INSTALL_DIR}/.${BIN_NAME}.tmp.$$"
cp "$BIN_SRC" "$TMP_INSTALL_BIN"
chmod 0755 "$TMP_INSTALL_BIN"
mv -f "$TMP_INSTALL_BIN" "$INSTALL_PATH"

if [ "$OS" = "Darwin" ] && command -v xattr >/dev/null 2>&1; then
  xattr -d com.apple.quarantine "$INSTALL_PATH" >/dev/null 2>&1 || true
fi

log ""
log "Successfully installed ${BIN_NAME} to ${INSTALL_PATH}"
if VERSION_OUT="$("$INSTALL_PATH" --version 2>&1)"; then
  log "Version: ${VERSION_OUT}"
fi

IN_PATH=0
case ":${PATH:-}:" in
  *":${INSTALL_DIR}:"*) IN_PATH=1 ;;
esac

if [ "$IN_PATH" -eq 0 ]; then
  log ""
  log "Note: ${INSTALL_DIR} is not currently in your PATH."
  log "Add it to your shell profile:"
  log "  zsh:  echo 'export PATH=\"${INSTALL_DIR}:\$PATH\"' >> ~/.zshrc && source ~/.zshrc"
  log "  bash: echo 'export PATH=\"${INSTALL_DIR}:\$PATH\"' >> ~/.bashrc && source ~/.bashrc"
  log "Or run in this session:"
  log "  export PATH=\"${INSTALL_DIR}:\$PATH\""
fi

log ""
log "Quick start:"
log "  dimo-code doctor                                    # Verify configuration & provider"
log "  dimo-code                                           # Launch interactive TUI"
log "  dimo-code exec --json --ephemeral \"Summarize repo\"  # Headless JSONL execution"
