# -*- coding: utf-8 -*-
"""Zero-hardcoding runtime configuration discovery for cadpeek (Linux servers & desktops)."""

from __future__ import annotations

import glob
import os
import shutil
import subprocess
from pathlib import Path


def get_cache_dir() -> Path:
    """Resolve cache directory from CADPEEK_CACHE_DIR > XDG_CACHE_HOME > ~/.cache/cadpeek."""
    env_dir = os.environ.get("CADPEEK_CACHE_DIR")
    if env_dir:
        return Path(env_dir).expanduser()
    xdg = os.environ.get("XDG_CACHE_HOME")
    if xdg:
        return Path(xdg).expanduser() / "cadpeek"
    return Path.home() / ".cache" / "cadpeek"


def find_oda_binary() -> Path | None:
    """Auto-discover ODAFileConverter without any machine-specific hardcoded paths.

    Search order:
    1. CADPEEK_ODA_BIN env var (file or directory containing ODAFileConverter)
    2. ODAFileConverter in PATH
    3. Common system & user installation directories (/opt, /usr/local/opt, ~/.local/opt, /usr/bin)
    """
    env_oda = os.environ.get("CADPEEK_ODA_BIN")
    if env_oda:
        p = Path(env_oda).expanduser()
        if p.is_file():
            return p.resolve()
        if p.is_dir():
            cand = p / "ODAFileConverter"
            if cand.is_file():
                return cand.resolve()
            matches = sorted(p.rglob("ODAFileConverter"))
            for m in matches:
                if m.is_file() and os.access(m, os.X_OK):
                    return m.resolve()

    in_path = shutil.which("ODAFileConverter")
    if in_path:
        # Resolve symlinks so LD_LIBRARY_PATH can locate Qt/ODA .so libraries next to the real binary
        return Path(in_path).resolve()

    patterns = [
        "/opt/ODAFileConverter*/ODAFileConverter",
        "/opt/ODAFileConverter*/usr/bin/ODAFileConverter*/ODAFileConverter",
        "/usr/local/opt/ODAFileConverter*/**/ODAFileConverter",
        str(Path.home() / ".local/opt/ODAFileConverter*/**/ODAFileConverter"),
        "/usr/bin/ODAFileConverter*/ODAFileConverter",
    ]
    for pat in patterns:
        for hit in sorted(glob.glob(pat, recursive=True), reverse=True):
            hp = Path(hit)
            if hp.is_file() and os.access(hp, os.X_OK):
                return hp.resolve()
    return None


def find_cjk_fonts() -> list[Path]:
    """Discover installed CJK fonts across Ubuntu/Debian/CentOS/RHEL/Kylin/Alpine."""
    found: list[Path] = []
    env_font = os.environ.get("CADPEEK_CJK_FONT")
    if env_font:
        p = Path(env_font).expanduser()
        if p.is_file():
            found.append(p)

    common_paths = [
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Medium.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        "/usr/share/fonts/wqy-zenhei/wqy-zenhei.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/usr/share/fonts/wqy-microhei/wqy-microhei.ttc",
        "/usr/share/fonts/truetype/arphic/uming.ttc",
    ]
    for cp in common_paths:
        p = Path(cp)
        if p.is_file() and p not in found:
            found.append(p)

    # Fallback: ask fontconfig for the default Chinese font on any Linux distro
    if not found and shutil.which("fc-match"):
        try:
            res = subprocess.run(
                ["fc-match", ":lang=zh", "-f", "%{file}"],
                capture_output=True, text=True, timeout=5,
            )
            fp = Path(res.stdout.strip())
            if res.returncode == 0 and fp.is_file():
                found.append(fp)
        except Exception:
            pass
    return found


def primary_cjk_font_name() -> str:
    """Return the font filename for ezdxf style assignment (e.g. NotoSansCJK-Regular.ttc)."""
    fonts = find_cjk_fonts()
    if fonts:
        return fonts[0].name
    return "NotoSansCJK-Regular.ttc"


def find_font_dirs() -> list[Path]:
    """Return deduplicated existing font directories from env, CJK fonts, and standard dirs."""
    candidates: list[Path] = []
    env_dirs = os.environ.get("CADPEEK_FONT_DIRS", "")
    if env_dirs:
        for entry in env_dirs.split(":"):
            entry = entry.strip()
            if entry:
                candidates.append(Path(entry).expanduser())

    for font_path in find_cjk_fonts():
        candidates.append(font_path.parent)

    candidates.extend([
        Path("/usr/share/fonts"),
        Path("/usr/local/share/fonts"),
        Path.home() / ".local" / "share" / "fonts",
    ])

    seen: set[Path] = set()
    result: list[Path] = []
    for cand in candidates:
        try:
            if cand.is_dir():
                resolved = cand.resolve()
                if resolved not in seen:
                    seen.add(resolved)
                    result.append(cand)
        except OSError:
            continue
    return result


def get_cache_max_bytes() -> int:
    """Return disk cache byte limit from CADPEEK_CACHE_MAX_GB (default 10.0 GB; <=0 disables)."""
    raw = os.environ.get("CADPEEK_CACHE_MAX_GB")
    if raw is None or not raw.strip():
        gb = 10.0
    else:
        try:
            gb = float(raw.strip())
        except ValueError:
            gb = 10.0
    if gb <= 0:
        return 0
    return int(gb * (1024**3))


def get_t3_conv_url() -> str | None:
    """Return optional external Tianzheng conversion service URL from CADPEEK_T3_CONV_URL."""
    raw = os.environ.get("CADPEEK_T3_CONV_URL")
    if not raw:
        return None
    stripped = raw.strip()
    return stripped or None


def resolve_ctb_path(ctb_arg: str | Path | None = None) -> Path | None:
    """Resolve a .ctb plot style table path from argument, CADPEEK_CTB, or standard CTB dirs."""
    candidates: list[str | Path] = []
    if ctb_arg is not None and str(ctb_arg).strip():
        candidates.append(ctb_arg)
    else:
        env_ctb = os.environ.get("CADPEEK_CTB", "").strip()
        if env_ctb:
            candidates.append(env_ctb)

    ctb_dirs = []
    env_ctb_dir = os.environ.get("CADPEEK_CTB_DIR", "").strip()
    if env_ctb_dir:
        ctb_dirs.append(Path(env_ctb_dir).expanduser())
    ctb_dirs.extend([
        get_cache_dir() / "ctb",
        Path.home() / ".config" / "cadpeek" / "ctb",
    ])

    for cand in candidates:
        p = Path(cand).expanduser()
        if p.is_file():
            return p.resolve()
        if not p.is_absolute():
            for d in ctb_dirs:
                sub = d / p.name
                if sub.is_file():
                    return sub.resolve()
    return None

