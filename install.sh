#!/usr/bin/env sh
# 卖鱼佬看图王 (Maiyulao CAD) one-line installer for Linux, macOS & Android (Termux)
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
# China mirror:
#   GH_PROXY=https://gh-proxy.com curl -fsSL https://gh-proxy.com/https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
set -eu

REPO="daugf2527/maiyulao-cad"
FALLBACK_VERSION="v8.0.0"
PROXY="${GH_PROXY:-}"

resolve_version() {
  if [ -n "${MAIYULAO_CAD_VERSION:-}" ] && [ "${MAIYULAO_CAD_VERSION}" != "latest" ]; then
    printf '%s' "${MAIYULAO_CAD_VERSION}"
    return
  fi
  tag="$(curl -fsSL --connect-timeout 8 --max-time 12 \
    -H "User-Agent: maiyulao-cad-installer" \
    "https://api.github.com/repos/${REPO}/releases/latest" 2>/dev/null \
    | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
    | head -n 1 || true)"
  if [ -n "$tag" ]; then
    printf '%s' "$tag"
  else
    printf '%s' "$FALLBACK_VERSION"
  fi
}

download_with_fallback() {
  raw_url="$1"
  out_file="$2"
  if [ -n "$PROXY" ]; then
    url="${PROXY%/}/${raw_url}"
    echo "   Downloading: ${url}"
    if curl -fL --connect-timeout 15 --progress-bar "$url" -o "$out_file"; then
      return 0
    fi
  fi
  echo "   Downloading: ${raw_url}"
  if curl -fL --connect-timeout 15 --progress-bar "$raw_url" -o "$out_file"; then
    return 0
  fi
  for mirror in "https://gh-proxy.com" "https://ghfast.top"; do
    url="${mirror}/${raw_url}"
    echo "   Direct failed, retrying mirror: ${url}" >&2
    if curl -fL --connect-timeout 15 --progress-bar "$url" -o "$out_file"; then
      return 0
    fi
  done
  return 1
}

VERSION="$(resolve_version)"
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

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "🐟 Installing 卖鱼佬看图王 (maiyulao-cad ${VERSION}) for ${OS_TAG}-${ARCH_TAG}..."
download_with_fallback "${BASE}/${ASSET}" "${TMP_DIR}/${ASSET}"

if download_with_fallback "${BASE}/SHA256SUMS.txt" "${TMP_DIR}/SHA256SUMS.txt" 2>/dev/null; then
  expected="$(grep " ${ASSET}\$" "${TMP_DIR}/SHA256SUMS.txt" | awk '{print $1}' | head -n 1 || true)"
  if [ -n "$expected" ]; then
    if command -v sha256sum >/dev/null 2>&1; then
      actual="$(sha256sum "${TMP_DIR}/${ASSET}" | awk '{print $1}')"
    elif command -v shasum >/dev/null 2>&1; then
      actual="$(shasum -a 256 "${TMP_DIR}/${ASSET}" | awk '{print $1}')"
    else
      actual=""
    fi
    if [ -n "$actual" ] && [ "$actual" != "$expected" ]; then
      echo "❌ SHA256 mismatch for ${ASSET}: expected ${expected}, got ${actual}" >&2
      exit 1
    fi
    [ -n "$actual" ] && echo "   SHA256 verified: ${actual}"
  fi
fi

tar -xzf "${TMP_DIR}/${ASSET}" -C "$TMP_DIR"
mkdir -p "$INSTALL_DIR"
install -m 0755 "${TMP_DIR}/maiyulao-cad" "${INSTALL_DIR}/maiyulao-cad"
ln -sf "${INSTALL_DIR}/maiyulao-cad" "${INSTALL_DIR}/cadpeek-rs"

echo "✅ Installed to ${INSTALL_DIR}/maiyulao-cad (alias: cadpeek-rs)"
if ! command -v maiyulao-cad >/dev/null 2>&1; then
  echo "💡 Add to PATH: export PATH=\"${INSTALL_DIR}:\$PATH\""
fi
"${INSTALL_DIR}/maiyulao-cad" --version
