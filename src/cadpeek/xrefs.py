# -*- coding: utf-8 -*-
"""DWG header probing, companion asset (XREF/IMAGE) resolution, and local XREF embedding."""

from __future__ import annotations

import urllib.error
import urllib.request
from pathlib import Path
from typing import Any, Callable

_TIANZHENG_MARKERS = (b"TCH_", b"TArch", b"Tangent")
_FUZZY_ASSET_EXTS = {".png", ".jpg", ".jpeg", ".tif", ".tiff", ".bmp", ".dwg", ".dxf"}


def probe_dwg_header(src: Path) -> dict[str, Any]:
    """Probe DWG version via ezdxf.dwginfo and scan first 64 KB for Tianzheng signatures."""
    src = Path(src)
    result: dict[str, Any] = {
        "is_dwg": False,
        "version_code": None,
        "release": None,
        "tianzheng_suspected": False,
    }
    try:
        if not src.is_file():
            return result
        try:
            from ezdxf import dwginfo

            info = dwginfo.dwg_file_info(src)
            ver = info.version
            rel = info.release
        except ImportError:
            with open(src, "rb") as f:
                ver_bytes = f.read(6)
            ver = ver_bytes.decode("ascii", errors="ignore")
            rel = ver
        if ver != "invalid" and ver.startswith("AC10"):
            result["is_dwg"] = True
            result["version_code"] = ver
            result["release"] = rel
            with open(src, "rb") as f:
                head = f.read(65536)
            result["tianzheng_suspected"] = any(marker in head for marker in _TIANZHENG_MARKERS)
    except Exception:
        return result
    return result


def convert_tianzheng_via_bridge(
    src_dwg: Path,
    out_dwg: Path,
    bridge_url: str | None = None,
    timeout: float = 120.0,
) -> Path | None:
    """Optionally send a Tianzheng-suspected DWG to an external t3-conv HTTP bridge for T3 conversion."""
    url = (bridge_url or "").strip()
    if not url or not Path(src_dwg).is_file():
        return None
    try:
        raw = Path(src_dwg).read_bytes()
        req = urllib.request.Request(
            url,
            data=raw,
            method="POST",
            headers={
                "Content-Type": "application/octet-stream",
                "X-Filename": Path(src_dwg).name,
            },
        )
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            if getattr(resp, "status", 200) != 200:
                return None
            converted = resp.read()
        if len(converted) < 16 or not converted[:4] == b"AC10":
            return None
        out_p = Path(out_dwg)
        out_p.parent.mkdir(parents=True, exist_ok=True)
        out_p.write_bytes(converted)
        return out_p
    except (urllib.error.URLError, OSError, ValueError):
        return None


def _resolve_asset_path(
    raw_path: str,
    search_dirs: list[Path],
    source_stem: str | None = None,
) -> Path | None:
    """Resolve Windows/POSIX relative or absolute asset paths against local search_dirs."""
    raw = (raw_path or "").strip()
    if not raw:
        return None
    posix_rel = raw.replace("\\", "/")
    rel_path = Path(posix_rel)
    basename = rel_path.name

    direct = Path(raw).expanduser()
    if direct.is_file():
        return direct.resolve()

    for base_dir in search_dirs:
        if not base_dir.is_dir():
            continue
        if not posix_rel.startswith("/") and ":" not in posix_rel[:3]:
            rel_cand = base_dir / posix_rel
            if rel_cand.is_file():
                return rel_cand.resolve()
        name_cand = base_dir / basename
        if name_cand.is_file():
            return name_cand.resolve()

    # Case-insensitive filename fallback for Windows-authored drawings on Linux
    lower_name = basename.lower()
    for base_dir in search_dirs:
        if not base_dir.is_dir():
            continue
        try:
            for item in base_dir.iterdir():
                if item.is_file() and item.name.lower() == lower_name:
                    return item.resolve()
        except OSError:
            continue

    # Fuzzy stem/suffix fallback for prefixed/renamed companion assets
    fname_ext = rel_path.suffix.lower()
    fname_stem = rel_path.stem
    if fname_ext in _FUZZY_ASSET_EXTS and fname_stem:
        ext_cands: list[Path] = []
        for base_dir in search_dirs:
            if not base_dir.is_dir():
                continue
            try:
                for item in sorted(base_dir.iterdir()):
                    if item.is_file() and item.suffix.lower() == fname_ext:
                        ext_cands.append(item)
            except OSError:
                continue

        src_low = source_stem.lower() if source_stem else ""
        if src_low:
            stem_matches = [c for c in ext_cands if c.stem.lower() == src_low]
            if len(stem_matches) == 1:
                return stem_matches[0].resolve()

        fname_low = fname_stem.lower()
        suffix_matches = [
            c for c in ext_cands
            if len(c.stem) >= 4
            and (fname_low.endswith(c.stem.lower()) or c.stem.lower().endswith(fname_low))
        ]
        if len(suffix_matches) == 1:
            return suffix_matches[0].resolve()
        if len(suffix_matches) > 1 and src_low:
            narrowed = [c for c in suffix_matches if src_low in c.stem.lower()]
            if len(narrowed) == 1:
                return narrowed[0].resolve()
    return None


def _default_asset_dirs(src: Path) -> list[Path]:
    src_dir = Path(src).expanduser().resolve().parent
    return [
        src_dir,
        src_dir / "xref",
        src_dir / "XREF",
        src_dir / "images",
    ]


def find_companion_assets(src: Path, doc: Any) -> dict[str, list[dict[str, str]]]:
    """Locate local XREF drawings and raster IMAGE/IMAGEDEF files referenced by doc."""
    src_path = Path(src).expanduser().resolve()
    source_stem = src_path.stem
    search_dirs = _default_asset_dirs(src_path)
    resolved_xrefs: list[dict[str, str]] = []
    missing_xrefs: list[dict[str, str]] = []
    resolved_images: list[dict[str, str]] = []
    missing_images: list[dict[str, str]] = []

    for blk in doc.blocks:
        if not getattr(blk.block, "is_xref", False):
            continue
        raw_path = (getattr(blk.block.dxf, "xref_path", "") or "").strip()
        found = _resolve_asset_path(raw_path, search_dirs, source_stem=source_stem)
        if found is not None:
            resolved_xrefs.append({
                "name": blk.name,
                "xref_path": raw_path,
                "resolved_path": str(found),
            })
        else:
            missing_xrefs.append({
                "name": blk.name,
                "xref_path": raw_path,
            })

    seen_image_names: set[str] = set()
    image_filenames: list[str] = []
    try:
        for idef in doc.objects.query("IMAGEDEF"):
            fn = (getattr(idef.dxf, "filename", "") or "").strip()
            if fn and fn not in seen_image_names:
                seen_image_names.add(fn)
                image_filenames.append(fn)
    except Exception:
        pass

    for ly in doc.layouts:
        for img in ly.query("IMAGE"):
            h = getattr(img.dxf, "image_def_handle", None)
            if h and h in doc.entitydb:
                fn = (getattr(doc.entitydb[h].dxf, "filename", "") or "").strip()
                if fn and fn not in seen_image_names:
                    seen_image_names.add(fn)
                    image_filenames.append(fn)

    for fn in image_filenames:
        found = _resolve_asset_path(fn, search_dirs, source_stem=source_stem)
        if found is not None:
            resolved_images.append({
                "filename": fn,
                "resolved_path": str(found),
            })
        else:
            missing_images.append({"filename": fn})

    return {
        "resolved_xrefs": resolved_xrefs,
        "missing_xrefs": missing_xrefs,
        "resolved_images": resolved_images,
        "missing_images": missing_images,
    }


def _safe_read_dxf(path_str: str) -> Any:
    import ezdxf
    from ezdxf import recover

    try:
        return ezdxf.readfile(path_str)
    except Exception:
        doc, _ = recover.readfile(path_str)
        return doc


def embed_local_xrefs(
    doc: Any,
    search_dirs: list[Path],
    convert_dwg_fn: Callable[[Path], Path] | None = None,
) -> list[str]:
    """Embed resolvable local DXF (or converted DWG) XREF blocks safely into host doc."""
    from ezdxf import xref as ez_xref

    embedded: list[str] = []
    dirs = [Path(d) for d in search_dirs]

    for blk in list(doc.blocks):
        if not getattr(blk.block, "is_xref", False):
            continue
        raw_path = (getattr(blk.block.dxf, "xref_path", "") or "").strip()
        if not raw_path:
            continue
        resolved = _resolve_asset_path(raw_path, dirs)
        if resolved is None:
            continue

        try:
            if resolved.suffix.lower() == ".dwg":
                if convert_dwg_fn is None:
                    continue
                dxf_path = Path(convert_dwg_fn(resolved))
            elif resolved.suffix.lower() == ".dxf":
                dxf_path = resolved
            else:
                continue

            blk.block.dxf.xref_path = str(dxf_path)
            ez_xref.embed(blk, search_paths=dirs, load_fn=_safe_read_dxf)
            embedded.append(blk.name)
        except Exception:
            try:
                blk.block.dxf.xref_path = raw_path
            except Exception:
                pass
            continue

    return embedded
