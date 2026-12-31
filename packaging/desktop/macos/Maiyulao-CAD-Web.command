#!/bin/sh
# Maiyulao CAD (maiyulao-cad) - double-click web viewer launcher for macOS.
#
# Double-click in Finder: Terminal opens and serves the embedded web viewer, which
# opens in your default browser. Close that Terminal window (or press Ctrl+C) to stop
# it; closing the window hangs the viewer up and it exits cleanly, leaving nothing
# running. To open a drawing directly, run:  maiyulao-cad web --open drawing.dwg
#
# First run: if macOS blocks the download, right-click this file and choose "Open".
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
if [ ! -x "$here/maiyulao-cad" ]; then
  echo "maiyulao-cad was not found next to this launcher: $here/maiyulao-cad" >&2
  exit 1
fi
exec "$here/maiyulao-cad" web --open "$@"
