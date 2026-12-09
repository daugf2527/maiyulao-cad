#!/usr/bin/env sh
# 卖鱼佬看图王 (Maiyulao CAD) one-line installer for Linux, macOS & Android (Termux)
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
# China mirror:
#   GH_PROXY=https://gh-proxy.com curl -fsSL https://gh-proxy.com/https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
set -eu

REPO="daugf2527/maiyulao-cad"
VERSION="${MAIYULAO_CAD_VERSION:-v6.3.3}"
PROXY="${GH_PROXY:-}"

OS="$(uname -s)"
OS_O="$(uname -o 2>/dev/null || true)"
ARCH="$(uname -m)"

IS_ANDROID=0
if [ "$OS_O" = "Android" ] || [ -n "${TERMUX_VERSION:-}" ] || [ -d "/system/fonts" ]; then
  IS_ANDROID=1
fi

if [ "$IS_ANDROID" = "1" ]; then
  OS_TAG="android"
  ARCH_TAG="aarch64"
  DEFAULT_DIR="${PREFIX:-$HOME/.local}/bin"
else
  DEFAULT_DIR="$HOME/.local/bin"
  case "$OS" in
    Linux)  OS_TAG="linux" ;;
    Darwin) OS_TAG="darwin" ;;
    *)
      echo "Unsupported OS: $OS (Windows users: use install.ps1)" >&2
      exit 1
      ;;
  esac
  case "$ARCH" in
    x86_64|amd64)  ARCH_TAG="x86_64" ;;
    aarch64|arm64)
      if [ "$OS_TAG" = "darwin" ]; then ARCH_TAG="arm64"; else ARCH_TAG="aarch64"; fi
      ;;
    *)
      echo "Unsupported architecture: $ARCH" >&2
      exit 1
      ;;
  esac
fi

INSTALL_DIR="${MAIYULAO_CAD_INSTALL_DIR:-$DEFAULT_DIR}"
ASSET="maiyulao-cad-${VERSION}-${OS_TAG}-${ARCH_TAG}.tar.gz"
BASE="https://github.com/${REPO}/releases/download/${VERSION}"
if [ -n "$PROXY" ]; then
  URL="${PROXY%/}/${BASE}/${ASSET}"
else
  URL="${BASE}/${ASSET}"
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "🐟 Installing 卖鱼佬看图王 (maiyulao-cad ${VERSION}) for ${OS_TAG}-${ARCH_TAG}..."
echo "   Downloading: ${URL}"
curl -fL --progress-bar "$URL" -o "${TMP_DIR}/${ASSET}"

tar -xzf "${TMP_DIR}/${ASSET}" -C "$TMP_DIR"
mkdir -p "$INSTALL_DIR"
install -m 0755 "${TMP_DIR}/maiyulao-cad" "${INSTALL_DIR}/maiyulao-cad"
ln -sf "${INSTALL_DIR}/maiyulao-cad" "${INSTALL_DIR}/cadpeek-rs"

echo "✅ Installed to ${INSTALL_DIR}/maiyulao-cad (alias: cadpeek-rs)"
if ! command -v maiyulao-cad >/dev/null 2>&1; then
  echo "💡 Add to PATH: export PATH=\"${INSTALL_DIR}:\$PATH\""
fi
"${INSTALL_DIR}/maiyulao-cad" --version
