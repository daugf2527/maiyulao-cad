#!/usr/bin/env bash
# Pack cadpeek + verified ODAFileConverter + Linux wheels into a single air-gapped server bundle (.tar.gz).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT_ARCHIVE="${1:-$PROJECT_DIR/dist/cadpeek-offline-linux-$(uname -m).tar.gz}"
PYTHON_BIN="${PYTHON_BIN:-python3}"

# Locate ODA directory automatically via cadpeek config (zero hardcoding!)
ODA_BIN_PATH="${CADPEEK_ODA_BIN:-}"
if [[ -z "$ODA_BIN_PATH" ]]; then
  ODA_BIN_PATH="$("$PYTHON_BIN" -c 'import sys; sys.path.insert(0, "'"$PROJECT_DIR"'/src"); from cadpeek.config import find_oda_binary; p = find_oda_binary(); print(p if p else "")')"
fi
if [[ -z "$ODA_BIN_PATH" || ! -e "$ODA_BIN_PATH" ]]; then
  echo "ERROR: Cannot find ODAFileConverter on this build host. Set CADPEEK_ODA_BIN=/path/to/ODAFileConverter" >&2
  exit 2
fi

# Capture the runtime directory containing ODAFileConverter + its Qt/ODA shared libraries
ODA_RUNTIME_DIR="$(dirname "$(realpath "$ODA_BIN_PATH")")"
echo "[pack-offline] Project : $PROJECT_DIR"
echo "[pack-offline] ODA dir : $ODA_RUNTIME_DIR"
echo "[pack-offline] Output  : $OUT_ARCHIVE"

STAGE="$(mktemp -d -t cadpeek_offline_XXXXXX)"
trap 'rm -rf "$STAGE"' EXIT
BUNDLE="$STAGE/cadpeek-offline"
mkdir -p "$BUNDLE/wheels" "$BUNDLE/oda" "$BUNDLE/scripts"

# Copy clean source tree
cp -a "$PROJECT_DIR/pyproject.toml" "$PROJECT_DIR/README.md" "$PROJECT_DIR/src" "$BUNDLE/"
cp -a "$PROJECT_DIR/scripts/install.sh" "$BUNDLE/scripts/install.sh"
chmod +x "$BUNDLE/scripts/install.sh"

# Copy ODA runtime (binary + bundled Qt/ODA libs)
cp -a "$ODA_RUNTIME_DIR/." "$BUNDLE/oda/"

# Download wheels for cadpeek[server] dependencies + build backend (setuptools/wheel)
echo "[pack-offline] Downloading Python wheels (cadpeek[server], shapely, networkx, mcp, fastapi, uvicorn, setuptools, wheel)..."
"$PYTHON_BIN" -m pip download -d "$BUNDLE/wheels" \
  "$PROJECT_DIR[server]" "shapely>=2.0.0" "networkx>=3.0" "mcp>=2.0.0" "fastapi>=0.115.0" "uvicorn>=0.30.0" "python-multipart>=0.0.9" "setuptools>=68" "wheel"

mkdir -p "$(dirname "$OUT_ARCHIVE")"
echo "[pack-offline] Compressing archive -> $OUT_ARCHIVE"
tar -C "$STAGE" -czf "$OUT_ARCHIVE" cadpeek-offline
ls -lh "$OUT_ARCHIVE"
echo "[pack-offline] Done! On any air-gapped Linux server run:"
echo "  tar -xzf $(basename "$OUT_ARCHIVE") && cd cadpeek-offline && ./scripts/install.sh --offline"
