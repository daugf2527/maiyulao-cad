#!/bin/sh
# Maiyulao CAD (maiyulao-cad) - direct web viewer launcher for Linux.
#
# Run `./Maiyulao-CAD-Web.sh` in a terminal (or right-click -> "Run as a Program"
# in GNOME Files) to start the embedded web viewer and open it in your browser.
# Pass an optional drawing path (`./Maiyulao-CAD-Web.sh drawing.dwg`) to open it.
# Close the terminal window (or press Ctrl+C) to stop the viewer cleanly.
set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
exe="$here/maiyulao-cad"
if [ ! -x "$exe" ]; then
  echo "Maiyulao-CAD-Web: executable maiyulao-cad was not found next to this launcher: $exe" >&2
  exit 1
fi

if [ ! -t 1 ] && [ "${MAIYULAO_NO_TERMINAL:-0}" != "1" ] && { [ -n "${DISPLAY:-}" ] || [ -n "${WAYLAND_DISPLAY:-}" ]; }; then
  if command -v xdg-terminal-exec >/dev/null 2>&1; then
    exec xdg-terminal-exec "$exe" web --open "$@"
  fi
fi

exec "$exe" web --open "$@"
