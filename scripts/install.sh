#!/usr/bin/env bash
# cadpeek bare-metal server installer (supports both online and air-gapped --offline installs).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

OFFLINE=0
SKIP_SYS_DEPS=0
if [[ "$(id -u)" -eq 0 ]]; then
  PREFIX="/opt/cadpeek"
  BIN_DIR="/usr/local/bin"
else
  PREFIX="${HOME}/.local/share/cadpeek"
  BIN_DIR="${HOME}/.local/bin"
fi
ODA_SRC=""
WHEELS_DIR=""
PYTHON_BIN="${PYTHON_BIN:-python3}"

usage() {
  cat << 'EOF'
Usage: ./scripts/install.sh [options]
  --offline             Air-gapped install using bundled wheels/ & oda/ directory
  --prefix <dir>        Install directory (default: /opt/cadpeek for root, ~/.local/share/cadpeek for user)
  --bin-dir <dir>       Symlink/wrapper target dir (default: /usr/local/bin or ~/.local/bin)
  --oda-dir <dir>       Path to extracted ODAFileConverter directory to copy into <prefix>/oda
  --wheels-dir <dir>    Directory containing pre-downloaded .whl files (for offline pip install)
  --python <bin>        Python >=3.10 binary (default: python3)
  --skip-sys-deps       Skip apt/dnf check for xvfb & fonts-noto-cjk
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --offline)       OFFLINE=1; shift ;;
    --prefix)        PREFIX="$2"; shift 2 ;;
    --bin-dir)       BIN_DIR="$2"; shift 2 ;;
    --oda-dir)       ODA_SRC="$2"; shift 2 ;;
    --wheels-dir)    WHEELS_DIR="$2"; shift 2 ;;
    --python)        PYTHON_BIN="$2"; shift 2 ;;
    --skip-sys-deps) SKIP_SYS_DEPS=1; shift ;;
    -h|--help)       usage; exit 0 ;;
    *)               echo "Unknown option: $1" >&2; usage; exit 2 ;;
  esac
done

# Auto-detect bundled offline assets if run from an extracted offline tarball
if [[ -z "$WHEELS_DIR" && -d "$PROJECT_DIR/wheels" ]]; then
  WHEELS_DIR="$PROJECT_DIR/wheels"
fi
if [[ -z "$ODA_SRC" && -d "$PROJECT_DIR/oda" ]]; then
  ODA_SRC="$PROJECT_DIR/oda"
fi

echo "[cadpeek-install] Prefix  : $PREFIX"
echo "[cadpeek-install] Bin dir : $BIN_DIR"
echo "[cadpeek-install] Offline : $OFFLINE"

# 1. Check / install system runtime dependencies (xvfb + CJK font + Qt XCB libs for ODA)
if [[ "$SKIP_SYS_DEPS" -eq 0 ]]; then
  MISSING_SYS=()
  command -v xvfb-run >/dev/null 2>&1 || MISSING_SYS+=(xvfb)
  if ! fc-list :lang=zh 2>/dev/null | grep -q .; then
    MISSING_SYS+=(fonts-noto-cjk)
  fi
  if [[ ${#MISSING_SYS[@]} -gt 0 ]]; then
    if [[ "$OFFLINE" -eq 0 && "$(id -u)" -eq 0 ]] && command -v apt-get >/dev/null 2>&1; then
      echo "[cadpeek-install] Installing system packages: ${MISSING_SYS[*]}"
      apt-get update -qq
      apt-get install -y --no-install-recommends "${MISSING_SYS[@]}" \
        libgl1 libxcb-xinerama0 libxcb-cursor0 libxkbcommon-x11-0 libfontconfig1 libdbus-1-3 || true
    else
      echo "[cadpeek-install] NOTICE: Missing system packages (${MISSING_SYS[*]})."
      echo "  Ubuntu/Debian: sudo apt install -y xvfb fonts-noto-cjk libgl1 libxcb-xinerama0 libxkbcommon-x11-0"
      echo "  CentOS/RHEL  : sudo dnf install -y xorg-x11-server-Xvfb google-noto-sans-cjk-fonts mesa-libGL"
    fi
  fi
fi

mkdir -p "$PREFIX" "$BIN_DIR"

# 2. Deploy ODAFileConverter if provided/bundled
ODA_DEST="$PREFIX/oda"
if [[ -n "$ODA_SRC" && -d "$ODA_SRC" ]]; then
  echo "[cadpeek-install] Deploying ODAFileConverter -> $ODA_DEST"
  rm -rf "$ODA_DEST"
  cp -a "$ODA_SRC" "$ODA_DEST"
fi

# 3. Create isolated Python virtual environment & install cadpeek
VENV_DIR="$PREFIX/venv"
if [[ ! -x "$VENV_DIR/bin/python" ]]; then
  echo "[cadpeek-install] Creating venv at $VENV_DIR"
  "$PYTHON_BIN" -m venv "$VENV_DIR"
fi

if [[ "$OFFLINE" -eq 1 ]]; then
  [[ -n "$WHEELS_DIR" && -d "$WHEELS_DIR" ]] || {
    echo "ERROR: --offline requires a wheels directory (pass --wheels-dir or build via scripts/pack-offline.sh)" >&2
    exit 2
  }
  echo "[cadpeek-install] Installing cadpeek offline from $WHEELS_DIR"
  "$VENV_DIR/bin/pip" install --no-index --find-links "$WHEELS_DIR" --upgrade --no-build-isolation "${PROJECT_DIR}[server]"
else
  echo "[cadpeek-install] Installing cadpeek online into $VENV_DIR"
  "$VENV_DIR/bin/pip" install --upgrade pip >/dev/null
  "$VENV_DIR/bin/pip" install --upgrade "${PROJECT_DIR}[server]"
fi

# 4. Install self-contained launcher wrapper into BIN_DIR
WRAPPER="$BIN_DIR/cadpeek"
cat > "$WRAPPER" << EOF
#!/usr/bin/env bash
set -euo pipefail
if [[ -z "\${CADPEEK_ODA_BIN:-}" && -d "$ODA_DEST" ]]; then
  export CADPEEK_ODA_BIN="$ODA_DEST"
fi
exec "$VENV_DIR/bin/cadpeek" "\$@"
EOF
chmod +x "$WRAPPER"

echo "[cadpeek-install] Installed launcher -> $WRAPPER"
echo "[cadpeek-install] Running self-check (cadpeek doctor)..."
"$WRAPPER" doctor || true
