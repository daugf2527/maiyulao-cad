#!/usr/bin/env python3
"""Sparse line-art visual metrics, multi-engine PDF rasterizers, and tiered corpus discovery.

Designed for CAD engineering drawings where 95-99% of pixels are white background:
  - Naive whole-image SSIM/MSE hides missing geometry and false-alarms on 1px anti-aliasing.
  - Pure Chamfer distance misses duplicate overdraw (repeated strokes at identical coords).
  - Therefore we pair tolerance-dilated foreground Precision/Recall/F1 + Symmetric Chamfer
    (via exact Euclidean Distance Transform) WITH foreground ink-density ratio (`ink_ratio`).
"""
from __future__ import annotations

import math
import shutil
import subprocess
import threading
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import numpy as np
from PIL import Image

_MUPDF_LOCK = threading.Lock()

try:
    from scipy.ndimage import distance_transform_edt as _scipy_edt
except ImportError:
    _scipy_edt = None


def _exact_disk_dilate(fg_mask: np.ndarray, radius_px: float) -> np.ndarray:
    """Exact Euclidean disk dilation (`dx^2 + dy^2 <= r^2`) in O(K * H * W) (~1ms for r<=4 on 900x900)."""
    r_int = math.ceil(radius_px)
    r_sq = radius_px * radius_px
    h, w = fg_mask.shape
    padded = np.pad(fg_mask, r_int, mode="constant", constant_values=False)
    out = np.zeros_like(fg_mask, dtype=bool)
    for dy in range(-r_int, r_int + 1):
        for dx in range(-r_int, r_int + 1):
            if dx * dx + dy * dy <= r_sq:
                out |= padded[r_int + dy : r_int + dy + h, r_int + dx : r_int + dx + w]
    return out


def _fast_edt_2d(bg_mask: np.ndarray) -> np.ndarray:
    """2D Euclidean distance transform: uses C scipy EDT when installed, else O(HW) two-pass chamfer (~3ms)."""
    if _scipy_edt is not None:
        return _scipy_edt(bg_mask)
    h, w = bg_mask.shape
    inf = np.float32(h + w + 10.0)
    d = np.where(bg_mask, inf, np.float32(0.0))
    diag = np.float32(1.41421356)
    one = np.float32(1.0)
    # Forward pass (vectorized per row; 900 iterations in C-backed numpy slices = ~2ms)
    for y in range(1, h):
        prev = d[y - 1]
        np.minimum(d[y], prev + one, out=d[y])
        np.minimum(d[y, 1:], prev[:-1] + diag, out=d[y, 1:])
        np.minimum(d[y, :-1], prev[1:] + diag, out=d[y, :-1])
    for x in range(1, w):
        np.minimum(d[:, x], d[:, x - 1] + one, out=d[:, x])
    # Backward pass
    for y in range(h - 2, -1, -1):
        nxt = d[y + 1]
        np.minimum(d[y], nxt + one, out=d[y])
        np.minimum(d[y, 1:], nxt[:-1] + diag, out=d[y, 1:])
        np.minimum(d[y, :-1], nxt[1:] + diag, out=d[y, :-1])
    for x in range(w - 2, -1, -1):
        np.minimum(d[:, x], d[:, x + 1] + one, out=d[:, x])
    return d

TIER1_VERSIONS = frozenset({"AC1021", "AC1032"})
TIER2_VERSIONS = frozenset({"AC1024", "AC1027"})
TIER3_VERSIONS = frozenset({"AC1015", "AC1018"})
FROZEN_DWG_VERSIONS = frozenset({"AC1009", "AC1012", "AC1014"})
EXCLUDED_PATH_TOKENS = frozenset({"libredwg", "gpl_libredwg"})


@dataclass(frozen=True)
class CorpusItem:
    path: Path
    rel_id: str
    ext: str
    dwg_version: str
    tier: str
    size_bytes: int


def classify_cad_file(path: Path, root: Path) -> CorpusItem | None:
    ext = path.suffix.lower()
    if ext not in {".dwg", ".dxf", ".pdf"}:
        return None
    rel_parts = {p.lower() for p in path.relative_to(root).parts}
    if rel_parts & EXCLUDED_PATH_TOKENS:
        return None
    size_bytes = path.stat().st_size
    rel_id = path.relative_to(root).as_posix()
    if ext == ".pdf":
        return CorpusItem(path, rel_id, ext, "PDF", "pdf_sheets", size_bytes)
    if ext == ".dxf":
        return CorpusItem(path, rel_id, ext, "DXF", "frozen_compat", size_bytes)
    header = path.read_bytes()[:6].decode("ascii", errors="replace")
    if header in TIER1_VERSIONS:
        tier = "tier1_core"
    elif header in TIER2_VERSIONS:
        tier = "tier2_compat"
    elif header in TIER3_VERSIONS:
        tier = "tier3_legacy_import"
    elif header in FROZEN_DWG_VERSIONS:
        tier = "frozen_compat"
    else:
        tier = "other_dwg"
    return CorpusItem(path, rel_id, ext, header, tier, size_bytes)


def _even_stride_pick(items: list[CorpusItem], quota: int) -> list[CorpusItem]:
    if quota <= 0 or not items:
        return []
    if len(items) <= quota:
        return list(items)
    # Prioritize production drawings first, then deterministic stride across size-sorted items
    prod = [it for it in items if it.rel_id.startswith("client-production/")]
    rest = [it for it in items if not it.rel_id.startswith("client-production/")]
    rest_sorted = sorted(rest, key=lambda x: (x.size_bytes, x.rel_id))
    # Filter out extreme multi-megabyte outliers in PR fast mode (> 4 MiB) when enough remain
    fast_pool = [it for it in rest_sorted if it.size_bytes <= 4_000_000]
    pool = fast_pool if len(fast_pool) >= quota else rest_sorted
    chosen = prod[:quota]
    rem = quota - len(chosen)
    if rem > 0 and pool:
        step = len(pool) / rem
        for idx in range(rem):
            chosen.append(pool[min(int(idx * step), len(pool) - 1)])
    return chosen


def discover_tiered_corpus(
    roots: list[Path],
    *,
    mode: str = "pr",
    pr_budget: int = 30,
) -> list[CorpusItem]:
    all_items: list[CorpusItem] = []
    seen_resolved: set[Path] = set()
    for root in roots:
        if not root.is_dir():
            continue
        for p in sorted(root.rglob("*")):
            if not p.is_file():
                continue
            rp = p.resolve()
            if rp in seen_resolved:
                continue
            item = classify_cad_file(p, root)
            if item is not None:
                seen_resolved.add(rp)
                all_items.append(item)
    if mode == "full" or len(all_items) <= pr_budget:
        return all_items

    by_tier: dict[str, list[CorpusItem]] = {}
    for it in all_items:
        by_tier.setdefault(it.tier, []).append(it)

    # Balanced PR allocation aligned with AGENTS.md 3-tier priority (14 Tier-1, 8 Tier-2, 5 Tier-3, 3 Frozen/DXF)
    quotas = {
        "tier1_core": max(1, round(pr_budget * 14 / 30)),
        "tier2_compat": max(1, round(pr_budget * 8 / 30)),
        "tier3_legacy_import": max(1, round(pr_budget * 5 / 30)),
        "frozen_compat": max(1, pr_budget - round(pr_budget * 14 / 30) - round(pr_budget * 8 / 30) - round(pr_budget * 5 / 30)),
    }
    selected: list[CorpusItem] = []
    for tier_name, q in quotas.items():
        selected.extend(_even_stride_pick(by_tier.get(tier_name, []), q))
    if len(selected) < pr_budget:
        picked_ids = {x.path for x in selected}
        leftovers = [x for x in all_items if x.path not in picked_ids and x.tier != "pdf_sheets"]
        selected.extend(_even_stride_pick(leftovers, pr_budget - len(selected)))
    selected = selected[:pr_budget]
    # Also attach up to 10 real PDF corpus sheets (vector or scanned raster) when present
    pdf_pool = by_tier.get("pdf_sheets", [])
    if pdf_pool:
        selected.extend(_even_stride_pick(pdf_pool, min(10, len(pdf_pool))))
    return selected


def _foreground_mask(image_path: Path, *, canvas_px: int = 900, crop_to_ink: bool = False) -> np.ndarray:
    """Extract binary line-art mask using energy-preserving BOX downsampling so 1px CAD strokes never vanish."""
    with Image.open(image_path) as im:
        gray = im.convert("L")
        arr_raw = np.asarray(gray, dtype=np.uint8)
        fg_raw = arr_raw < 242
        if crop_to_ink:
            ys, xs = np.nonzero(fg_raw)
            if len(xs) > 0 and len(ys) > 0:
                pad = 4
                x0 = max(int(xs.min()) - pad, 0)
                y0 = max(int(ys.min()) - pad, 0)
                x1 = min(int(xs.max()) + pad + 1, fg_raw.shape[1])
                y1 = min(int(ys.max()) + pad + 1, fg_raw.shape[0])
                fg_raw = fg_raw[y0:y1, x0:x1]
        # Convert foreground to 255 ink energy on 0 background; BOX downsample preserves every 1px line!
        ink_img = Image.fromarray(np.where(fg_raw, np.uint8(255), np.uint8(0)), mode="L")
        w, h = ink_img.size
        scale = canvas_px / max(w, h, 1)
        nw = max(16, round(w * scale))
        nh = max(16, round(h * scale))
        resized = ink_img.resize((nw, nh), Image.Resampling.BOX)
        canvas = Image.new("L", (canvas_px, canvas_px), color=0)
        canvas.paste(resized, ((canvas_px - nw) // 2, (canvas_px - nh) // 2))
        arr = np.asarray(canvas, dtype=np.uint8)
    return arr >= 16


def line_art_similarity(
    candidate_img: Path,
    reference_img: Path,
    *,
    tol_px: float = 2.5,
    canvas_px: int = 900,
    crop_to_ink: bool = False,
) -> dict[str, Any]:
    """Compute sparse line-art similarity via EDT Chamfer + tolerance F1 + ink ratio."""
    cand = _foreground_mask(candidate_img, canvas_px=canvas_px, crop_to_ink=crop_to_ink)
    ref = _foreground_mask(reference_img, canvas_px=canvas_px, crop_to_ink=crop_to_ink)
    cand_ink = int(np.count_nonzero(cand))
    ref_ink = int(np.count_nonzero(ref))

    if cand_ink == 0 and ref_ink == 0:
        return {
            "cand_ink_px": 0,
            "ref_ink_px": 0,
            "ink_ratio": 1.0,
            "precision_tol": 1.0,
            "recall_tol": 1.0,
            "f1_tol": 1.0,
            "symmetric_chamfer_px": 0.0,
        }
    if cand_ink == 0 or ref_ink == 0:
        return {
            "cand_ink_px": cand_ink,
            "ref_ink_px": ref_ink,
            "ink_ratio": 0.0 if ref_ink > 0 else float("inf"),
            "precision_tol": 0.0,
            "recall_tol": 0.0,
            "f1_tol": 0.0,
            "symmetric_chamfer_px": float(canvas_px),
        }

    ref_dilated = _exact_disk_dilate(ref, tol_px)
    cand_dilated = _exact_disk_dilate(cand, tol_px)
    precision = float(np.mean(ref_dilated[cand]))
    recall = float(np.mean(cand_dilated[ref]))
    f1 = (2.0 * precision * recall / (precision + recall)) if (precision + recall) > 0 else 0.0

    dist_to_ref = _fast_edt_2d(~ref)
    dist_to_cand = _fast_edt_2d(~cand)
    sym_chamfer = float(0.5 * (np.mean(dist_to_ref[cand]) + np.mean(dist_to_cand[ref])))
    ink_ratio = cand_ink / max(ref_ink, 1)

    return {
        "cand_ink_px": cand_ink,
        "ref_ink_px": ref_ink,
        "ink_ratio": round(ink_ratio, 4),
        "precision_tol": round(precision, 4),
        "recall_tol": round(recall, 4),
        "f1_tol": round(f1, 4),
        "symmetric_chamfer_px": round(sym_chamfer, 4),
    }


def rasterize_pdf_multi_engine(pdf_path: Path, work_dir: Path, *, dpi: int = 120) -> dict[str, Any]:
    """Render page 1 of a PDF across independent external engines (Poppler, Ghostscript, MuPDF)."""
    work_dir.mkdir(parents=True, exist_ok=True)
    engines: dict[str, Path] = {}
    errors: dict[str, str] = {}

    if shutil.which("pdftoppm"):
        prefix = work_dir / "poppler"
        cp = subprocess.run(
            ["pdftoppm", "-png", "-r", str(dpi), "-f", "1", "-l", "1", str(pdf_path), str(prefix)],
            check=False,
            capture_output=True,
            text=True,
            timeout=45,
        )
        pages = sorted(work_dir.glob("poppler-*.png"))
        if cp.returncode == 0 and pages:
            engines["poppler"] = pages[0]
        else:
            errors["poppler"] = (cp.stderr or cp.stdout or f"rc={cp.returncode}")[:240]

    if shutil.which("gs"):
        gs_out = work_dir / "ghostscript.png"
        cp = subprocess.run(
            [
                "gs",
                "-dSAFER",
                "-dBATCH",
                "-dNOPAUSE",
                "-dFirstPage=1",
                "-dLastPage=1",
                "-sDEVICE=png16m",
                f"-r{dpi}",
                f"-sOutputFile={gs_out}",
                str(pdf_path),
            ],
            check=False,
            capture_output=True,
            text=True,
            timeout=45,
        )
        if cp.returncode == 0 and gs_out.is_file() and gs_out.stat().st_size > 0:
            engines["ghostscript"] = gs_out
        else:
            errors["ghostscript"] = (cp.stderr or cp.stdout or f"rc={cp.returncode}")[:240]

    try:
        try:
            import pymupdf as _mupdf
        except ImportError:
            import fitz as _mupdf  # type: ignore[no-redef]

        with _MUPDF_LOCK:
            doc = _mupdf.open(pdf_path)
            try:
                mupdf_out = work_dir / "mupdf.png"
                pix = doc[0].get_pixmap(dpi=dpi, alpha=False)
                pix.save(mupdf_out)
                engines["mupdf"] = mupdf_out
            finally:
                doc.close()
    except ImportError:
        pass
    except (RuntimeError, ValueError, OSError) as exc:
        errors["mupdf"] = str(exc)[:240]

    pairwise: dict[str, Any] = {}
    names = sorted(engines)
    min_f1 = 1.0
    for idx, a in enumerate(names):
        for b in names[idx + 1 :]:
            sim = line_art_similarity(engines[a], engines[b], tol_px=2.5)
            pairwise[f"{a}_vs_{b}"] = sim
            if sim["ref_ink_px"] > 0 or sim["cand_ink_px"] > 0:
                min_f1 = min(min_f1, sim["f1_tol"])

    ok = len(errors) == 0 and len(engines) >= 2 and (min_f1 >= 0.90 or math.isclose(min_f1, 0.90))
    return {
        "ok": ok,
        "engines_succeeded": names,
        "engine_paths": {k: str(v) for k, v in engines.items()},
        "errors": errors,
        "min_pairwise_f1": round(min_f1, 4),
        "pairwise": pairwise,
    }
