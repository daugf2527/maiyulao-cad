#!/bin/sh
# Maiyulao CAD (maiyulao-cad) - add the web viewer to the Linux desktop.
#
# Writes a freedesktop.org Desktop Entry (spec 1.5) for the current user so the
# viewer shows up in the application menu and in "Open With" for .dwg / .dxf
# (shared-mime-info types image/vnd.dwg and image/vnd.dxf). It never changes the
# default application for those types.
#
# The entry runs `maiyulao-cad web --open %f` with Terminal=true: the viewer lives in
# that terminal window, and closing the window (SIGHUP) or Ctrl+C stops it cleanly,
# so repeated launches never leave servers running in the background.
#
# Usage:
#   ./install-desktop-entry.sh               # binary next to this script
#   ./install-desktop-entry.sh --exe PATH    # explicit maiyulao-cad binary
#   ./install-desktop-entry.sh --print       # print the entry, write nothing
#   ./install-desktop-entry.sh --uninstall   # remove the entry and its icon
set -eu

APP_ID="maiyulao-cad-web"
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
exe=""
mode="install"

usage() {
  sed -n '2,/^set -eu$/p' "$0" | sed -e '$d' -e 's/^# \{0,1\}//'
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --exe)
      [ "$#" -ge 2 ] || { echo "install-desktop-entry: --exe needs a path" >&2; exit 2; }
      exe="$2"
      shift
      ;;
    --exe=*) exe="${1#--exe=}" ;;
    --print) mode="print" ;;
    --uninstall) mode="uninstall" ;;
    -h|--help) usage; exit 0 ;;
    *) echo "install-desktop-entry: unknown option: $1" >&2; exit 2 ;;
  esac
  shift
done

data_home="${XDG_DATA_HOME:-}"
case "$data_home" in
  /*) ;;
  *) data_home="${HOME:?HOME is not set}/.local/share" ;;  # spec: ignore unset or relative
esac
apps_dir="$data_home/applications"
entry="$apps_dir/$APP_ID.desktop"
icon_dir="$data_home/maiyulao-cad"
icon="$icon_dir/maiyulao-cad.png"

refresh_menus() {
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$apps_dir" >/dev/null 2>&1 || true
  fi
}

if [ "$mode" = "uninstall" ]; then
  rm -f "$entry" "$icon"
  rmdir "$icon_dir" 2>/dev/null || true
  refresh_menus
  echo "Removed $entry"
  exit 0
fi

[ -n "$exe" ] || exe="$script_dir/maiyulao-cad"
case "$exe" in
  /*) ;;
  *) exe="$(pwd -P)/$exe" ;;
esac
if [ ! -f "$exe" ] || [ ! -x "$exe" ]; then
  echo "install-desktop-entry: no executable maiyulao-cad at $exe" >&2
  exit 1
fi
newline='
'
case "$exe" in
  *"$newline"*) echo "install-desktop-entry: the binary path contains a newline" >&2; exit 1 ;;
esac

# Desktop Entry values are escaped twice: first as an Exec argument (inside double
# quotes, \ " ` $ take a backslash), then as a string value (\ becomes \\), and a
# literal % is written %% so it is not read as a field code.
exec_arg=$(printf '%s' "$exe" | sed -e 's/[\\"`$]/\\&/g' -e 's/\\/\\\\/g' -e 's/%/%%/g')
try_exec=$(printf '%s' "$exe" | sed -e 's/\\/\\\\/g')

icon_line=""
if [ -f "$script_dir/maiyulao-cad.png" ]; then
  icon_line="Icon=$(printf '%s' "$icon" | sed -e 's/\\/\\\\/g')"
fi

render_entry() {
  cat <<ENTRY
[Desktop Entry]
Type=Application
Version=1.5
Name=Maiyulao CAD Web Viewer
Name[zh_CN]=卖鱼佬看图王 Web 看图
GenericName=DWG/DXF Viewer
GenericName[zh_CN]=DWG/DXF 看图
Comment=Open DWG/DXF drawings in the embedded web viewer (close the terminal window to stop it)
Comment[zh_CN]=用内置 Web 看图界面打开 DWG/DXF 图纸（关闭终端窗口即可退出）
TryExec=$try_exec
Exec="$exec_arg" web --open %f
Terminal=true
Categories=Graphics;Viewer;Engineering;
MimeType=image/vnd.dwg;image/vnd.dxf;
Keywords=CAD;DWG;DXF;drawing;viewer;
StartupNotify=false
ENTRY
  if [ -n "$icon_line" ]; then
    printf '%s\n' "$icon_line"
  fi
}

if [ "$mode" = "print" ]; then
  render_entry
  exit 0
fi

mkdir -p "$apps_dir"
if [ -n "$icon_line" ]; then
  mkdir -p "$icon_dir"
  cp "$script_dir/maiyulao-cad.png" "$icon"
fi
tmp="$entry.tmp.$$"
render_entry > "$tmp"
chmod 0644 "$tmp"
mv -f "$tmp" "$entry"
refresh_menus

message="Added \"Maiyulao CAD Web Viewer\" to the application menu and to Open With for .dwg/.dxf."
echo "$message"
echo "Desktop entry: $entry"
if [ ! -t 1 ] && command -v notify-send >/dev/null 2>&1; then
  notify-send "Maiyulao CAD" "$message" >/dev/null 2>&1 || true
fi
