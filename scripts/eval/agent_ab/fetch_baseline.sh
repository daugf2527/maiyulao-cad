#!/usr/bin/env bash
# Download the pinned v11.6.0 baseline binary and verify it against baseline.lock.json.
# Usage: scripts/eval/agent_ab/fetch_baseline.sh [target]   (default target: linux-x86_64)
# Prints the absolute path of the verified binary on success; exits non-zero on any mismatch.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LOCK="$HERE/baseline.lock.json"
TARGET="${1:-linux-x86_64}"
read_lock() { python3 -c "import json,sys;d=json.load(open('$LOCK'));print(eval(sys.argv[1]))" "$1"; }
TAG="$(read_lock "d['release_tag']")"
REPO="$(read_lock "d['repo']")"
ASSET="$(read_lock "d['targets']['$TARGET']['asset']")"
WANT_BIN="$(read_lock "d['targets']['$TARGET']['binary_sha256']")"
WANT_ASSET="$(read_lock "d['targets']['$TARGET']['asset_sha256']")"
ROOT="$(cd "$HERE/../../.." && pwd)"
DEST="${CADPEEK_EVAL_OUT:-$ROOT/.oracle_eval}/baselines/$TAG-$TARGET"
mkdir -p "$DEST"
cd "$DEST"
if [[ ! -f "$ASSET" ]]; then
  gh release download "$TAG" --repo "$REPO" --pattern "$ASSET" --pattern SHA256SUMS.txt --clobber >&2
fi
grep -F " $ASSET" SHA256SUMS.txt | sha256sum -c - >&2
echo "$WANT_ASSET  $ASSET" | sha256sum -c - >&2
MEMBER="$(read_lock "d['targets']['$TARGET']['binary_path_in_archive']")"
tar -xzf "$ASSET" "$MEMBER"
GOT_BIN="$(sha256sum maiyulao-cad | cut -d' ' -f1)"
if [[ "$GOT_BIN" != "$WANT_BIN" ]]; then
  echo "binary sha256 mismatch: got $GOT_BIN want $WANT_BIN" >&2
  exit 3
fi
chmod +x maiyulao-cad
echo "$DEST/maiyulao-cad"
