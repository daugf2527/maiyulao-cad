#!/usr/bin/env sh
# 卖鱼佬看图王 (Maiyulao CAD) one-line installer for Linux, macOS & Android (Termux)
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
# China mirror:
#   GH_PROXY=https://gh-proxy.com curl -fsSL https://gh-proxy.com/https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
set -eu

REPO="daugf2527/maiyulao-cad"
FALLBACK_VERSION="v11.1.0"
PROXY="${GH_PROXY:-}"
SKIP_VERIFY="${MAIYULAO_SKIP_VERIFY:-0}"

for arg in "$@"; do
  case "$arg" in
    --skip-verify)
      SKIP_VERIFY="1"
      ;;
    -h|--help)
      echo "Usage: install.sh [--skip-verify]"
      exit 0
      ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 1
      ;;
  esac
done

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

# Pinned official release SHA-256 checksums (prevents mirror tampering even when binaries come via mirrors)
lookup_builtin_sha256() {
  ver="$1"
  asset_name="$2"
  case "${ver}:${asset_name}" in
    v11.1.0:maiyulao-cad-v11.1.0-android-aarch64.tar.gz)
      printf '%s' "b3ea6805f78948dba4cc6c40c62db54a6e7310264083775cf6adc56c004a0e2d"
      ;;
    v11.1.0:maiyulao-cad-v11.1.0-darwin-arm64.tar.gz)
      printf '%s' "c2cb77959af6886a3b1e0d1365da588e7352b4f611186140f3b553e1b10c2eb4"
      ;;
    v11.1.0:maiyulao-cad-v11.1.0-darwin-x86_64.tar.gz)
      printf '%s' "08f180d3034bf6964c0472e98a64cb51ae7ba7cd392fd707670ee1729a1410fb"
      ;;
    v11.1.0:maiyulao-cad-v11.1.0-linux-aarch64.tar.gz)
      printf '%s' "cf095a0e3fbe61b21ab35e0e1384e73b484828929c98c6851c1517584f80487f"
      ;;
    v11.1.0:maiyulao-cad-v11.1.0-linux-x86_64.tar.gz)
      printf '%s' "2867796cc28535ae89ece9fbf975c475862318fc29f90cfaf91288dcfb49b77a"
      ;;
    v11.1.0:maiyulao-cad-v11.1.0-windows-x86_64.zip)
      printf '%s' "93341e4f2582a1387fb5f956eb569a86cd48147c48cddc305a01250fabb799b9"
      ;;
    v11.0.0:maiyulao-cad-v11.0.0-android-aarch64.tar.gz)
      printf '%s' "866662aa06af781fe955644f60ed2365dea27a11338d50fc3d1590387552f20f"
      ;;
    v11.0.0:maiyulao-cad-v11.0.0-darwin-arm64.tar.gz)
      printf '%s' "1bd8521f1d3a6844c96eb697a351ca37c7408346ae094e696c5ec720c129a6d0"
      ;;
    v11.0.0:maiyulao-cad-v11.0.0-darwin-x86_64.tar.gz)
      printf '%s' "a8f135588f23b61328eb45a911b2f9580f1dcd2b21c3182871c653e49c093ee6"
      ;;
    v11.0.0:maiyulao-cad-v11.0.0-linux-aarch64.tar.gz)
      printf '%s' "0f6331a0dc49430799b7b12baa0d51da6d50bdacae9cbcf43cf6704146707e1a"
      ;;
    v11.0.0:maiyulao-cad-v11.0.0-linux-x86_64.tar.gz)
      printf '%s' "fd072a947acfe0b67a0ae2b59d2e7451dad71d99b9b119dda88d17e5594f84ed"
      ;;
    v11.0.0:maiyulao-cad-v11.0.0-windows-x86_64.zip)
      printf '%s' "b1d0b8d096a6f429cddf8f2abd1bf904eef7b7cf5fe58363451d4f6da24fd947"
      ;;
    v10.0.0:maiyulao-cad-v10.0.0-android-aarch64.tar.gz)
      printf '%s' "e3c78bd2b06e663435a0c7fb0e71de0ffa3de89826da74852c88764a83ebc660"
      ;;
    v10.0.0:maiyulao-cad-v10.0.0-darwin-arm64.tar.gz)
      printf '%s' "27818a793faabd08303aea69d6b9092287f630af20284d5664ec4a92b9edf458"
      ;;
    v10.0.0:maiyulao-cad-v10.0.0-darwin-x86_64.tar.gz)
      printf '%s' "507dbca89badb061a1f56db407adb4e780cb5ca8605464416bee91e088bafb4f"
      ;;
    v10.0.0:maiyulao-cad-v10.0.0-linux-aarch64.tar.gz)
      printf '%s' "5432a27931f2875d140984ad0ca9e0df26f1fa143ae68ac57e368f8b4db578b9"
      ;;
    v10.0.0:maiyulao-cad-v10.0.0-linux-x86_64.tar.gz)
      printf '%s' "e74c7681962760e3b4344418d71ee81bade0e4f3211d122bbb4606f65253e474"
      ;;
    v10.0.0:maiyulao-cad-v10.0.0-windows-x86_64.zip)
      printf '%s' "8b0bb3e43e72c0cb8c16513380a5a09be245aadc471206ea21eba430fe5022ea"
      ;;
    v8.0.2:maiyulao-cad-v8.0.2-android-aarch64.tar.gz)
      printf '%s' "3f5e0e6c3c0e4b758c29288aac3ff675a5265f80c951776656fd07c0d3ba8feb"
      ;;
    v8.0.2:maiyulao-cad-v8.0.2-darwin-arm64.tar.gz)
      printf '%s' "8fc2b9ec07bc067d35519883dca3e6ef1dabe5ec2364c21b7954c35cd6666ebe"
      ;;
    v8.0.2:maiyulao-cad-v8.0.2-darwin-x86_64.tar.gz)
      printf '%s' "1cd318e9f12f23c09f3030d55bf2b2b52b5289a8dea00110629a0112befaaea2"
      ;;
    v8.0.2:maiyulao-cad-v8.0.2-linux-aarch64.tar.gz)
      printf '%s' "16ae457d4771563600e3357379fecf56e1bd351f27e5ea9b77c0f600e0a1df72"
      ;;
    v8.0.2:maiyulao-cad-v8.0.2-linux-x86_64.tar.gz)
      printf '%s' "4b52723ffdcfbfa79938eb6a4aa1e22cd6b96c7cf114a067fdfa5f3d683e8b6f"
      ;;
    v8.0.2:maiyulao-cad-v8.0.2-windows-x86_64.zip)
      printf '%s' "ddebfdcd01701b5cb07cc7a051654b96fe7e23905189c51233c1a5f9534694a5"
      ;;
    v8.0.1:maiyulao-cad-v8.0.1-android-aarch64.tar.gz)
      printf '%s' "c97da098f27fe98e71d82b106eaa107f5d8eb4478d2e418a979b1748899c283e"
      ;;
    v8.0.1:maiyulao-cad-v8.0.1-darwin-arm64.tar.gz)
      printf '%s' "af93c4e7bbb8bfc3ecdc14f6d45c45e448d09a2150c26a66adf37cb9a3ba404f"
      ;;
    v8.0.1:maiyulao-cad-v8.0.1-darwin-x86_64.tar.gz)
      printf '%s' "6ec185090d6236bfeb23edd782ad46b9b78b5a3c0099aec7367d800e736fd548"
      ;;
    v8.0.1:maiyulao-cad-v8.0.1-linux-aarch64.tar.gz)
      printf '%s' "8f44a38acdcab036e414e0da042d695bfadde670a1293912a87338649959bc4a"
      ;;
    v8.0.1:maiyulao-cad-v8.0.1-linux-x86_64.tar.gz)
      printf '%s' "324f88e6779ef6cf91d92f87cece763317077dc2eba55054042ab344e99d0de9"
      ;;
    v8.0.1:maiyulao-cad-v8.0.1-windows-x86_64.zip)
      printf '%s' "37df9225236d2b7cf35c8563908822b1a999a0c6491f10defe1598df1f1fbbe2"
      ;;
    *)
      return 1
      ;;
  esac
}

parse_sha256sums() {
  sums_file="$1"
  asset_name="$2"
  tr -d '\r' < "$sums_file" | awk -v f="${asset_name}" '{name=$2; sub(/^\*/, "", name); if (name == f) {print $1; exit}}' | tr '[:upper:]' '[:lower:]'
}

is_valid_sha256() {
  val="$1"
  [ "${#val}" -eq 64 ] || return 1
  case "$val" in
    *[!0-9a-f]*) return 1 ;;
    *) return 0 ;;
  esac
}

resolve_expected_sha256() {
  ver="$1"
  asset_name="$2"
  sums_url="$3"
  sums_file="$4"

  if builtin_hash="$(lookup_builtin_sha256 "$ver" "$asset_name" 2>/dev/null || true)" && [ -n "$builtin_hash" ]; then
    echo "   Using built-in official SHA256 checksum for ${asset_name}." >&2
    printf '%s' "$builtin_hash"
    return 0
  fi

  echo "   Fetching official SHA256SUMS.txt..." >&2
  if curl -fsSL --proto '=https' --connect-timeout 8 --max-time 20 "$sums_url" -o "$sums_file"; then
    :
  elif [ -n "$PROXY" ]; then
    proxy_clean="${PROXY%/}"
    case "$proxy_clean" in
      https://*) ;;
      *)
        echo "❌ Refusing non-HTTPS GH_PROXY (${proxy_clean}) for SHA256SUMS.txt verification." >&2
        return 1
        ;;
    esac
    proxy_sums_url="${proxy_clean}/${sums_url}"
    echo "   Direct fetch failed; using user-specified GH_PROXY for SHA256SUMS.txt: ${proxy_sums_url}" >&2
    if ! curl -fsSL --proto '=https' --connect-timeout 8 --max-time 20 "$proxy_sums_url" -o "$sums_file"; then
      echo "❌ Failed to download SHA256SUMS.txt via direct GitHub and user-specified GH_PROXY." >&2
      echo "   Refusing to install without verification (pass --skip-verify or MAIYULAO_SKIP_VERIFY=1 to override)." >&2
      return 1
    fi
  else
    echo "❌ Failed to download official SHA256SUMS.txt from ${sums_url}." >&2
    echo "   Refusing to install without verification (set GH_PROXY if behind a trusted proxy, or pass --skip-verify / MAIYULAO_SKIP_VERIFY=1 to override)." >&2
    return 1
  fi

  expected_hash="$(parse_sha256sums "$sums_file" "$asset_name")"
  if [ -z "$expected_hash" ]; then
    echo "❌ No SHA256 entry found for ${asset_name} in SHA256SUMS.txt." >&2
    return 1
  fi
  if ! is_valid_sha256 "$expected_hash"; then
    echo "❌ Invalid SHA256 format for ${asset_name}: ${expected_hash}" >&2
    return 1
  fi
  printf '%s' "$expected_hash"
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
  DEFAULT_DIR="${PREFIX:-$HOME/.local}/bin"
  case "$ARCH" in
    aarch64|arm64)
      OS_TAG="android"
      ARCH_TAG="aarch64"
      ;;
    x86_64|amd64)
      echo "⚠️  Detected Android/Waydroid environment on ${ARCH}; using linux-x86_64 binary instead of android-aarch64." >&2
      OS_TAG="linux"
      ARCH_TAG="x86_64"
      ;;
    *)
      echo "Unsupported Android architecture: $ARCH (only aarch64/arm64 and x86_64 fallback are supported)" >&2
      exit 1
      ;;
  esac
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

if [ "$SKIP_VERIFY" = "1" ]; then
  echo "⚠️  WARNING: Skipping SHA256 verification (--skip-verify / MAIYULAO_SKIP_VERIFY=1). Proceeding without integrity check!" >&2
else
  expected="$(resolve_expected_sha256 "${VERSION}" "${ASSET}" "${BASE}/SHA256SUMS.txt" "${TMP_DIR}/SHA256SUMS.txt")"
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "${TMP_DIR}/${ASSET}" | awk '{print $1}' | tr '[:upper:]' '[:lower:]')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "${TMP_DIR}/${ASSET}" | awk '{print $1}' | tr '[:upper:]' '[:lower:]')"
  elif command -v openssl >/dev/null 2>&1; then
    actual="$(openssl dgst -sha256 "${TMP_DIR}/${ASSET}" | awk '{print $NF}' | tr '[:upper:]' '[:lower:]')"
  else
    echo "❌ Cannot verify ${ASSET}: neither sha256sum, shasum, nor openssl is installed." >&2
    exit 1
  fi
  if [ "$actual" != "$expected" ]; then
    echo "❌ SHA256 mismatch for ${ASSET}: expected ${expected}, got ${actual}" >&2
    exit 1
  fi
  echo "   SHA256 verified: ${actual}"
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
