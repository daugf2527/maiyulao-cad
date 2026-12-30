#!/usr/bin/env python3
"""Stage the double-click web viewer launchers into a release archive directory (#892).

Release archives used to carry only the bare CLI binary, which a desktop user cannot
start meaningfully by double-clicking (it needs a subcommand and exits 2). This copies
the tracked launchers from ``packaging/desktop/<platform>/`` next to the binary with the
line endings and permissions their platform needs, independent of how git checked them
out (``core.autocrlf`` on Windows runners would otherwise decide):

* ``windows``: ``Maiyulao-CAD-Web.cmd`` (CRLF, as cmd.exe requires for reliable parsing)
* ``linux``:   ``Maiyulao-CAD-Web.sh`` (LF, 0755) + ``install-desktop-entry.sh`` (LF, 0755) + ``maiyulao-cad.png`` icon
* ``macos``:   ``Maiyulao-CAD-Web.command`` (LF, 0755)

Usage: ``python3 scripts/ci/stage_desktop_launchers.py --platform linux dist_bin``
"""

from __future__ import annotations

import argparse
import shutil
import sys
from dataclasses import dataclass
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
DESKTOP_DIR = REPO_ROOT / "packaging" / "desktop"
ICON_SOURCE = REPO_ROOT / "assets" / "logo-400.png"


@dataclass(frozen=True)
class Launcher:
    source: Path
    name: str
    newline: bytes
    executable: bool


LAUNCHERS: dict[str, tuple[Launcher, ...]] = {
    "windows": (
        Launcher(DESKTOP_DIR / "windows" / "Maiyulao-CAD-Web.cmd", "Maiyulao-CAD-Web.cmd", b"\r\n", False),
    ),
    "linux": (
        Launcher(DESKTOP_DIR / "linux" / "Maiyulao-CAD-Web.sh", "Maiyulao-CAD-Web.sh", b"\n", True),
        Launcher(DESKTOP_DIR / "linux" / "install-desktop-entry.sh", "install-desktop-entry.sh", b"\n", True),
    ),
    "macos": (
        Launcher(DESKTOP_DIR / "macos" / "Maiyulao-CAD-Web.command", "Maiyulao-CAD-Web.command", b"\n", True),
    ),
}

# Extra binary assets copied verbatim (the Linux desktop entry points its Icon= at it).
ASSETS: dict[str, tuple[tuple[Path, str], ...]] = {
    "linux": ((ICON_SOURCE, "maiyulao-cad.png"),),
}


def normalize_newlines(raw: bytes, newline: bytes) -> bytes:
    """Rewrite every line ending (CRLF, CR or LF) as ``newline``; ensure a final one."""
    lines = raw.replace(b"\r\n", b"\n").replace(b"\r", b"\n").split(b"\n")
    if lines and lines[-1] == b"":
        lines.pop()
    return newline.join(lines) + newline


def stage(platform: str, dest: Path) -> list[Path]:
    if platform not in LAUNCHERS:
        raise ValueError(f"unknown platform {platform!r}; expected one of {sorted(LAUNCHERS)}")
    dest.mkdir(parents=True, exist_ok=True)
    staged: list[Path] = []
    for launcher in LAUNCHERS[platform]:
        target = dest / launcher.name
        target.write_bytes(normalize_newlines(launcher.source.read_bytes(), launcher.newline))
        target.chmod(0o755 if launcher.executable else 0o644)
        staged.append(target)
    for source, name in ASSETS.get(platform, ()):
        target = dest / name
        shutil.copyfile(source, target)
        target.chmod(0o644)
        staged.append(target)
    return staged


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--platform", required=True, choices=sorted(LAUNCHERS))
    parser.add_argument("dest", type=Path, help="archive staging directory (e.g. dist_bin)")
    args = parser.parse_args(argv)
    for path in stage(args.platform, args.dest):
        print(f"staged {path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
