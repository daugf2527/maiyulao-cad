#!/usr/bin/env python3
"""Core metrics, 4-state honest tallying, 8x8 spatial grid line-art parity, and ODA DXF tag diff.

Enforces project scoring discipline (`TEST_PLAN.md` & `paired-edit-v2/METHOD.md`):
  - 4-state honest ledger: `strict_pass`, `diff`, `refused`, `fail` (all kept in `total` denominator).
  - Refusals (`refused`) and field drifts (`diff`) NEVER count as `strict_pass`.
  - Ratchet check: `fail == 0` AND `strict_pass >= baseline_strict_pass`.
"""
from __future__ import annotations

import hashlib
import math
import os
import shutil
import subprocess
import tempfile
import threading
from collections import Counter
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, TextIO

import numpy as np
from ezdxf.lldxf.const import DXFStructureError
from ezdxf.lldxf.tagger import ascii_tags_loader
from ezdxf.lldxf.tags import group_tags
from PIL import Image

try:
    from scipy.ndimage import distance_transform_edt as _scipy_edt
except ImportError:
    _scipy_edt = None

_MUPDF_LOCK = threading.Lock()
TIER1_VERSIONS = frozenset({"AC1021", "AC1032"})
TIER2_VERSIONS = frozenset({"AC1024", "AC1027"})
TIER3_VERSIONS = frozenset({"AC1015", "AC1018"})
FROZEN_DWG_VERSIONS = frozenset({"AC1009", "AC1012", "AC1014"})
EXCLUDED_PATH_TOKENS = frozenset({"libredwg", "gpl_libredwg"})


@dataclass
class Tally:
    """Honest 4-state ledger: refusals and field differences stay in the denominator."""

    strict_pass: int = 0
    diff: int = 0
    refused: int = 0
    fail: int = 0
    records: list[dict[str, Any]] = field(default_factory=list)

    def record(self, status: str, item_id: str, **detail: Any) -> None:
        if status not in {"strict_pass", "diff", "refused", "fail"}:
            raise ValueError(f"Invalid 4-state status: {status}")
        setattr(self, status, getattr(self, status) + 1)
        self.records.append({"id": item_id, "status": status, **detail})

    @property
    def total(self) -> int:
        return self.strict_pass + self.diff + self.refused + self.fail

    def to_dict(self, *, keep_non_pass_limit: int = 25) -> dict[str, Any]:
        # Hard failures gate CI, so every one of them is kept (and listed first) even
        # when hundreds of soft diffs would otherwise push them past the sample cap.
        fails = [r for r in self.records if r["status"] == "fail"]
        others = [r for r in self.records if r["status"] not in {"strict_pass", "fail"}]
        return {
            "strict_pass": self.strict_pass,
            "diff": self.diff,
            "refused": self.refused,
            "fail": self.fail,
            "total": self.total,
            "strict_rate": round(self.strict_pass / max(self.total, 1), 4),
            "fail_samples": fails,
            "non_pass_samples": fails + others[: max(keep_non_pass_limit - len(fails), 0)],
        }


def run_eval(runner: Any, workspace: Path, code: str) -> tuple[int, Any, str]:
    """Unwrap the eval response while preserving the runner's status and diagnostics."""
    rc, payload, error = runner(["eval", "--workspace", str(workspace), "--json", "--code", code])
    return rc, payload.get("result") or {}, error


def load_mupdf():
    """Keep MuPDF optional and support installations predating the pymupdf import."""
    try:
        import pymupdf
    except ImportError:
        import fitz as pymupdf  # type: ignore[no-redef]
    return pymupdf


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fp:
        for chunk in iter(lambda: fp.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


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


def stride_slice(items: list[CorpusItem], limit: int) -> list[CorpusItem]:
    if len(items) <= limit or limit <= 0:
        return list(items)
    step = len(items) / limit
    return [items[min(int(i * step), len(items) - 1)] for i in range(limit)]


def _even_stride_pick(items: list[CorpusItem], quota: int) -> list[CorpusItem]:
    if quota <= 0 or not items:
        return []
    if len(items) <= quota:
        return list(items)
    prod = [it for it in items if it.rel_id.startswith("client-production/")]
    rest = [it for it in items if not it.rel_id.startswith("client-production/")]
    rest_sorted = sorted(rest, key=lambda x: (x.size_bytes, x.rel_id))
    fast_pool = [it for it in rest_sorted if it.size_bytes <= 4_000_000]
    pool = fast_pool if len(fast_pool) >= quota else rest_sorted
    chosen = prod[:quota]
    rem = quota - len(chosen)
    if rem > 0:
        chosen.extend(stride_slice(pool, rem))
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

    quotas = {
        "tier1_core": max(1, round(pr_budget * 14 / 30)),
        "tier2_compat": max(1, round(pr_budget * 8 / 30)),
        "tier3_legacy_import": max(1, round(pr_budget * 5 / 30)),
        "frozen_compat": max(
            1,
            pr_budget - round(pr_budget * 14 / 30) - round(pr_budget * 8 / 30) - round(pr_budget * 5 / 30),
        ),
    }
    selected: list[CorpusItem] = []
    for tier_name, q in quotas.items():
        selected.extend(_even_stride_pick(by_tier.get(tier_name, []), q))
    if len(selected) < pr_budget:
        picked_ids = {x.path for x in selected}
        leftovers = [x for x in all_items if x.path not in picked_ids and x.tier != "pdf_sheets"]
        selected.extend(_even_stride_pick(leftovers, pr_budget - len(selected)))
    selected = selected[:pr_budget]
    pdf_pool = by_tier.get("pdf_sheets", [])
    if pdf_pool:
        selected.extend(_even_stride_pick(pdf_pool, min(10, len(pdf_pool))))
    return selected


# ---------------------------------------------------------------------------
# Sparse Line-Art + 8x8 Spatial Grid Ink Parity (Catches Nyquist/OFF-layer/Flip/Flyaway)
# ---------------------------------------------------------------------------
def _exact_disk_dilate(fg_mask: np.ndarray, radius_px: float) -> np.ndarray:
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
    if _scipy_edt is not None:
        return _scipy_edt(bg_mask)
    h, w = bg_mask.shape
    inf = np.float32(h + w + 10.0)
    d = np.where(bg_mask, inf, np.float32(0.0))
    diag = np.float32(1.41421356)
    one = np.float32(1.0)
    for y in range(1, h):
        prev = d[y - 1]
        np.minimum(d[y], prev + one, out=d[y])
        np.minimum(d[y, 1:], prev[:-1] + diag, out=d[y, 1:])
        np.minimum(d[y, :-1], prev[1:] + diag, out=d[y, :-1])
    for x in range(1, w):
        np.minimum(d[:, x], d[:, x - 1] + one, out=d[:, x])
    for y in range(h - 2, -1, -1):
        nxt = d[y + 1]
        np.minimum(d[y], nxt + one, out=d[y])
        np.minimum(d[y, 1:], nxt[:-1] + diag, out=d[y, 1:])
        np.minimum(d[y, :-1], nxt[1:] + diag, out=d[y, :-1])
    for x in range(w - 2, -1, -1):
        np.minimum(d[:, x], d[:, x + 1] + one, out=d[:, x])
    return d


def _foreground_mask(image_path: Path, *, canvas_px: int = 896, crop_to_ink: bool = False) -> np.ndarray:
    """Energy-preserving BOX downsampling so 1px CAD strokes never disappear during resize."""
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


def _grid_8x8_stats(cand: np.ndarray, ref: np.ndarray) -> dict[str, Any]:
    """Compare foreground occupancy across an 8x8 spatial grid (64 cells)."""
    n = 8
    ch, cw = cand.shape[0] // n, cand.shape[1] // n
    c_grid = cand[: ch * n, : cw * n].reshape(n, ch, n, cw).mean(axis=(1, 3))
    r_grid = ref[: ch * n, : cw * n].reshape(n, ch, n, cw).mean(axis=(1, 3))
    active_ref = r_grid >= 0.003
    active_cand = c_grid >= 0.003
    ref_cells = int(np.count_nonzero(active_ref))
    cand_cells = int(np.count_nonzero(active_cand))
    if ref_cells == 0 and cand_cells == 0:
        cell_jaccard = 1.0
    else:
        inter = int(np.count_nonzero(active_ref & active_cand))
        union = int(np.count_nonzero(active_ref | active_cand))
        cell_jaccard = inter / max(union, 1)
    # Catch vanished hatch region (ref cell has >=3% ink, cand cell drops to 0)
    vanished_cells = int(np.count_nonzero((r_grid >= 0.03) & (c_grid < 0.002)))
    # Catch leaked OFF/FROZEN layer region (ref cell is empty, cand cell has >=3% ink)
    leaked_cells = int(np.count_nonzero((r_grid < 0.002) & (c_grid >= 0.03)))
    return {
        "active_cells_cand": cand_cells,
        "active_cells_ref": ref_cells,
        "grid_8x8_jaccard": round(float(cell_jaccard), 4),
        "vanished_ink_cells": vanished_cells,
        "leaked_ink_cells": leaked_cells,
    }


def line_art_similarity(
    candidate_img: Path,
    reference_img: Path,
    *,
    tol_px: float = 2.5,
    canvas_px: int = 896,
    crop_to_ink: bool = False,
) -> dict[str, Any]:
    cand = _foreground_mask(candidate_img, canvas_px=canvas_px, crop_to_ink=crop_to_ink)
    ref = _foreground_mask(reference_img, canvas_px=canvas_px, crop_to_ink=crop_to_ink)
    cand_ink = int(np.count_nonzero(cand))
    ref_ink = int(np.count_nonzero(ref))
    grid_info = _grid_8x8_stats(cand, ref)

    if cand_ink == 0 or ref_ink == 0:
        both_blank = cand_ink == ref_ink
        score = float(both_blank)
        return {
            "cand_ink_px": cand_ink,
            "ref_ink_px": ref_ink,
            "ink_ratio": float("inf") if cand_ink else score,
            "precision_tol": score,
            "recall_tol": score,
            "f1_tol": score,
            "symmetric_chamfer_px": 0.0 if both_blank else float(canvas_px),
            **grid_info,
        }

    ref_dilated = _exact_disk_dilate(ref, tol_px)
    cand_dilated = _exact_disk_dilate(cand, tol_px)
    precision = float(np.mean(ref_dilated[cand]))
    recall = float(np.mean(cand_dilated[ref]))
    f1 = (2.0 * precision * recall / (precision + recall)) if (precision + recall) > 0 else 0.0
    dist_to_ref = _fast_edt_2d(~ref)
    dist_to_cand = _fast_edt_2d(~cand)
    sym_chamfer = float(0.5 * (np.mean(dist_to_ref[cand]) + np.mean(dist_to_cand[ref])))
    return {
        "cand_ink_px": cand_ink,
        "ref_ink_px": ref_ink,
        "ink_ratio": round(cand_ink / max(ref_ink, 1), 4),
        "precision_tol": round(precision, 4),
        "recall_tol": round(recall, 4),
        "f1_tol": round(f1, 4),
        "symmetric_chamfer_px": round(sym_chamfer, 4),
        **grid_info,
    }


def rasterize_pdf_multi_engine(pdf_path: Path, work_dir: Path, *, dpi: int = 120) -> dict[str, Any]:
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
        with _MUPDF_LOCK, load_mupdf().open(pdf_path) as doc:
            mupdf_out = work_dir / "mupdf.png"
            doc[0].get_pixmap(dpi=dpi, alpha=False).save(mupdf_out)
            engines["mupdf"] = mupdf_out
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


# ---------------------------------------------------------------------------
# ODA DWG -> ACAD2018 DXF Strict Handle & Group-Code Tag Auditor
# Specifically tracks historical bugs: 370 lineweight, 360 dict, SEQEND, XDATA 1001, DSTYLE
# ---------------------------------------------------------------------------
class OdaDxfAuditError(ValueError):
    """An ODA DXF export the strict tag audit cannot read: unreadable, malformed, incomplete, or
    holding one handle twice. A `ValueError`, so a caller that caught that before still does."""


def _handle_value(handle: str) -> int | None:
    try:
        return int(handle, 16)
    except ValueError:
        return None


@contextmanager
def _open_oda_dxf(dxf_path: Path) -> Iterator[TextIO]:
    """Open an ODA DXF export; a read or structure error while it is open is raised as `OdaDxfAuditError`."""
    try:
        with dxf_path.open(encoding="utf-8", errors="surrogateescape") as stream:
            yield stream
    except OSError as exc:
        raise OdaDxfAuditError(f"Cannot read ODA DXF export {dxf_path}: {exc}") from exc
    except DXFStructureError as exc:
        raise OdaDxfAuditError(f"Malformed ODA DXF export {dxf_path}: {exc}") from exc


def _dxf_header_handseed(dxf_path: Path) -> int | None:
    """`$HANDSEED` of a DXF's HEADER section, or None when the export has no usable one.

    The HEADER section comes first, so reading stops at its end.
    """
    with _open_oda_dxf(dxf_path) as stream:
        section = None
        pending_name = want_seed = False
        for tag in ascii_tags_loader(stream):
            if tag.code == 0:
                if section == "HEADER" or tag.value == "EOF":
                    return None
                pending_name, want_seed = tag.value == "SECTION", False
            elif pending_name and tag.code == 2:
                section, pending_name = str(tag.value), False
                if section != "HEADER":
                    return None
            elif section == "HEADER" and tag.code == 9:
                want_seed = str(tag.value) == "$HANDSEED"
            elif section == "HEADER" and want_seed and tag.code == 5:
                value = _handle_value(str(tag.value).strip())
                return value if value is not None and value > 0 else None
    return None


def added_handles_from_receipt(receipt: dict[str, Any]) -> set[str]:
    """The handles an edit allocated, read from the `changes` of an `include_changes: true` receipt.

    An add that makes several objects (a center mark) lists every one in `handles`.
    """
    added: set[str] = set()
    for c in receipt.get("changes") or []:
        if isinstance(c, dict) and c.get("op") == "add":
            added.update(str(h).upper() for h in [c.get("handle_hex"), *(c.get("handles") or [])] if h)
    return added


# Group codes whose value is a handle: the object's own (5, 105), its owner and other pointers
# (320-369, 390-399, 480-481) and XDATA handles (1005). Objects the export makes move from one export
# to the next, so a reference to one is compared by what the object holds besides these.
def _is_handle_code(code: int) -> bool:
    return code in {5, 105, 1005} or 320 <= code <= 369 or 390 <= code <= 399 or 480 <= code <= 481


def _content_signature(grp: Any) -> str:
    return repr(tuple((t.code, str(t.value)) for t in grp if not _is_handle_code(t.code) and t.code != 102))


def _snapshot_dxf_tags(dxf_path: Path, first_new_handle: int | None = None) -> dict[str, Any]:
    layers: list[tuple[str | None, str | None]] = []
    seqends: Counter[tuple[str | None, str | None]] = Counter()
    per_handle: dict[str, dict[str, Any]] = {}
    owners: dict[str, str] = {}
    round_trip: dict[str, str] = {}
    contents: dict[str, str] = {}
    types: dict[str, str] = {}
    entries: dict[str, list[tuple[str, str]]] = {}
    xdicts: dict[str, str] = {}
    last = None
    seen_values: set[int] = set()
    with _open_oda_dxf(dxf_path) as stream:
        for grp in group_tags(ascii_tags_loader(stream)):
            last = grp[0].value
            handle = str(grp.get_first_value(5, "") or "").upper()
            if last == "LAYER":
                layers.append((handle, str(grp.get_first_value(2, ""))))
            elif last == "SEQEND":
                seqends[(handle, str(grp.get_first_value(330, "")).upper())] += 1
            if handle and last not in {"SECTION", "ENDSEC", "EOF", "TABLE", "ENDTAB"}:
                # Each handle is one object. A second one under it would overwrite the first in every map
                # below and hide its drift, so the export is refused instead ("1A" and "01A" are one handle).
                value = _handle_value(handle)
                if handle in types or (value is not None and value in seen_values):
                    raise OdaDxfAuditError(f"Duplicate DXF handle {handle} in {dxf_path}")
                if value is not None:
                    seen_values.add(value)
                lw_370 = tuple(t.value for t in grp if t.code == 370)
                dict_360 = tuple(str(t.value).upper() for t in grp if t.code == 360)
                xdata_apps = tuple(str(t.value).upper() for t in grp if t.code == 1001)
                # The owner is the last 330 before the first subclass; reactors come before it. The
                # extension dictionary is the 360 of the {ACAD_XDICTIONARY group there.
                in_xdict = False
                for t in grp:
                    if t.code == 100:
                        break
                    if t.code == 102:
                        in_xdict = str(t.value).upper() == "{ACAD_XDICTIONARY"
                    elif t.code == 360 and in_xdict:
                        xdicts[handle] = str(t.value).upper()
                    elif t.code == 330 and not in_xdict:
                        owners[handle] = str(t.value).upper()
                keys = sorted(str(t.value) for t in grp if t.code == 3)
                contents[handle] = _content_signature(grp)
                types[handle] = str(last)
                if last == "DICTIONARY":
                    # Each entry is a name (3) and the handle (350 or 360) it maps to.
                    name, listed = None, []
                    for t in grp:
                        if t.code == 3:
                            name = str(t.value)
                        elif t.code in {350, 360} and name is not None:
                            listed.append((name, str(t.value).upper()))
                            name = None
                    entries[handle] = listed
                if last == "DICTIONARY" and "ACAD_XREC_ROUNDTRIP" in keys:
                    round_trip[handle] = "+".join(keys)
                has_dstyle = "ACAD" in xdata_apps and any(str(t.value) == "DSTYLE" for t in grp if t.code == 1000)
                per_handle[handle] = {
                    "type": last,
                    "layer": grp.get_first_value(8, None),
                    "lw_370": lw_370,
                    "dict_360": dict_360,
                    "xdata_1001": xdata_apps,
                    "has_dstyle": has_dstyle,
                }
    if last != "EOF" or not layers:
        raise OdaDxfAuditError(f"Incomplete ODA DXF export: {dxf_path}")
    # The export writes objects the DWG lacks, such as the round-trip data of tables, view styles and
    # attributes. It numbers them with the next free handles, so they move with every object an edit
    # adds and an added entity can take the handle one of them had before. No handle from the first
    # one an edit allocated up was in the source DWG, since an edit allocates past every handle of it:
    # leave out such objects and the records they own, and compare what a reference to one points at.
    def made_by_export(handle: str) -> bool:
        value = _handle_value(handle) if first_new_handle is not None else None
        return handle in round_trip or (value is not None and value >= first_new_handle)

    def reference(handle: str) -> str:
        if handle in round_trip:
            return round_trip[handle]
        return f"exported:{contents.get(handle, '?')}" if made_by_export(handle) else handle

    for handle, row in list(per_handle.items()):
        at, seen = handle, set()
        while at in owners and not made_by_export(at) and at not in seen:
            seen.add(at)
            at = owners[at]
        if made_by_export(at):
            del per_handle[handle]
        else:
            # Keep the handles as exported too: a reference to an object the edit wrote is told by them.
            row["dict_360_raw"] = row["dict_360"]
            row["dict_360"] = tuple(reference(h) for h in row["dict_360"])
    return {
        "layers": layers,
        "seqends": seqends,
        "handles": per_handle,
        "owners": owners,
        "contents": contents,
        "types": types,
        "entries": entries,
        "xdicts": xdicts,
    }


# The named XRECORDs the drawing writes into the named objects dictionary besides the entities an
# edit adds (rust/cadpeek_rs/src/drawing/lineage/storage.rs, area.rs, pdf.rs). A first write allocates
# its handle after the added entities, and no receipt change lists it.
EDIT_RECORD_KEYS = frozenset({"MAIYULAO_LINEAGE_V1", "MAIYULAO_NET_AREAS_V1", "MAIYULAO_PDF_PARENTS_V1"})


# Entries every named objects dictionary of an AC1015+ drawing lists, which tell it from another
# dictionary at the root of the ownership tree.
_NAMED_OBJECTS_KEYS = frozenset({"ACAD_GROUP", "ACAD_LAYOUT"})


def _named_objects_root(snapshot: dict[str, Any]) -> str | None:
    """The named objects dictionary: the DICTIONARY nothing owns (owner 0, or none written).

    When the export holds more than one such dictionary, it is the one that lists the entries every
    named objects dictionary does; a root that cannot be told apart is none.
    """
    roots = [
        h for h, t in snapshot["types"].items() if t == "DICTIONARY" and snapshot["owners"].get(h, "0") in {"0", ""}
    ]
    if len(roots) > 1:
        roots = [h for h in roots if {n.upper() for n, _ in snapshot["entries"].get(h, [])} & _NAMED_OBJECTS_KEYS]
    return roots[0] if len(roots) == 1 else None


def _records_the_edit_wrote(s0: dict[str, Any], s1: dict[str, Any]) -> set[str]:
    """The handles of the named XRECORDs an edit first wrote, as the after export shows them.

    Each is held the way `storage::write_named` writes one: an XRECORD the named objects dictionary
    owns and lists once, soft (350) or hard (360), under one of `EDIT_RECORD_KEYS` listed once. The
    record itself owns nothing; the one object the export may hang under it is its extension
    dictionary, with the export's own data for it. A key the before export's dictionary already lists
    is rewritten in place, so it is no new record.
    """
    root = _named_objects_root(s1)
    if root is None:
        return set()
    listed = s1["entries"].get(root, [])
    before_root = _named_objects_root(s0)
    had = {name.upper() for name, _ in s0["entries"].get(before_root, [])} if before_root else set()
    names = Counter(name.upper() for name, _ in listed)
    targets = Counter(h for _, h in listed)
    children: dict[str, set[str]] = {}
    for child, owner in s1["owners"].items():
        children.setdefault(owner, set()).add(child)
    return {
        h
        for name, h in listed
        if name.upper() in EDIT_RECORD_KEYS
        and name.upper() not in had
        and names[name.upper()] == 1
        and targets[h] == 1
        and s1["types"].get(h) == "XRECORD"
        and s1["owners"].get(h) == root
        and children.get(h, set()) <= ({s1["xdicts"][h]} if h in s1["xdicts"] else set())
    }


def _objects_the_edit_wrote(s0: dict[str, Any], s1: dict[str, Any], added: set[str]) -> set[str]:
    """Every object of the after export the edit accounts for: the entities it added, the records
    `_records_the_edit_wrote` accepts, and whatever the export holds under either of them."""
    heads = set(added) | _records_the_edit_wrote(s0, s1)

    def under_head(handle: str) -> bool:
        at, seen = handle, set()
        while at not in heads and at in s1["owners"] and at not in seen:
            seen.add(at)
            at = s1["owners"][at]
        return at in heads

    return heads | {h for h in s1["types"] if under_head(h)}


def _export_objects_left_in_place(
    s0: dict[str, Any], s1: dict[str, Any], first_new: int, edit_objects: set[str]
) -> tuple[int, int]:
    """How many objects past `first_new` do not behave as objects the export made, and how many
    objects past it in the after export are neither one of those nor anything the edit wrote.

    Leaving them out rests on the edit allocating past every handle of the source DWG. Check it on
    the exports themselves rather than on the allocator: an object the export made moves up with the
    handles the edit took, while one from the source DWG keeps its handle. Every object the before
    export holds from `first_new` up must therefore come back in the after export, in the same order,
    holding the same, at a higher handle.

    The after export may hold objects past `first_new` that are none of the before export's: the
    export's data for an added entity, and records the edit writes besides the entities its receipt
    lists, such as the `MAIYULAO_LINEAGE_V1` XRECORD a first edit of an AC1021+ DWG adds to the named
    objects dictionary (#1306). They take handles among the moved objects, so the before objects are
    matched in order as a subsequence of the after ones rather than pair by pair. Those objects,
    `edit_objects` (`_objects_the_edit_wrote`), are left out of the after ones before the match, and
    every after object the match leaves over is counted as unexplained, such as an unknown record
    between two moved objects.
    """

    def past(snapshot: dict[str, Any]) -> list[tuple[int, str]]:
        rows = ((_handle_value(h), h) for h in snapshot["contents"])
        return sorted((v, h) for v, h in rows if v is not None and v >= first_new)

    after = [(v, h, s1["contents"][h]) for v, h in past(s1) if h not in edit_objects]

    misplaced = 0
    matched: set[int] = set()
    at = 0
    for v0, h0 in past(s0):
        # Both lists ascend, so the earliest match leaves the most room for the objects after it.
        j = next((j for j in range(at, len(after)) if after[j][0] > v0 and after[j][2] == s0["contents"][h0]), None)
        if j is None:
            misplaced += 1
        else:
            matched.add(j)
            at = j + 1
    unexplained = sum(1 for j in range(len(after)) if j not in matched)
    return misplaced, unexplained


def oda_batch_convert_to_dxf(oda_bin: str, dwg_map: dict[str, Path], timeout: int = 90) -> dict[str, Path]:
    """Batch-convert multiple DWGs to ACAD2018 DXF in a single ODAFileConverter invocation."""
    td = Path(tempfile.mkdtemp(prefix="oda_batch_"))
    in_dir = td / "in"
    out_dir = td / "out"
    in_dir.mkdir()
    out_dir.mkdir()
    for key, src in dwg_map.items():
        shutil.copy2(src, in_dir / f"{key}.dwg")
    cmd = [oda_bin, str(in_dir), str(out_dir), "ACAD2018", "DXF", "0", "1", "*.dwg"]
    if shutil.which("xvfb-run"):
        cmd = ["xvfb-run", "-a", *cmd]
    env = {k: v for k, v in os.environ.items() if k not in {"WAYLAND_DISPLAY", "DISPLAY", "XAUTHORITY"}}
    subprocess.run(cmd, check=False, capture_output=True, timeout=timeout, env=env)
    return {k: out_dir / f"{k}.dxf" for k in dwg_map if (out_dir / f"{k}.dxf").is_file()}


def oda_strict_compare_pair(
    before_dxf: Path,
    after_dxf: Path,
    added_handles: set[str],
) -> dict[str, Any]:
    """Compare untouched handles between two ODA-exported DXFs for silent collateral mutations.

    `added_handles` are the handles the edit allocated (`added_handles_from_receipt`). An edit
    allocates past every handle of the source DWG, so the first of them also bounds which handles
    in either export belong to objects the export made itself. `export_objects_left_in_place`
    counts the objects past it that kept their handle or changed, which that bound cannot explain,
    and `unexplained_new_objects` the after objects past it that are neither those moved objects,
    nor owned by an added entity, nor a record the edit writes (`EDIT_RECORD_KEYS`).

    An untouched object may list an object the edit wrote among its 360 references, as the named
    objects dictionary does when it owns its entries hard. Such references are left out of the after
    export's list before the lists are compared; every other 360 reference must stay as it was.

    The edit may allocate handles before its first add, which the receipt does not list. The before
    export's `$HANDSEED` bounds the source DWG's handles too, so when it is below the first added
    handle it is the bound instead (`source_handle_bound`), and the after objects from it up to the
    first added handle are the edit's own (`edit_prelude_objects`). A seed set too low leaves source
    objects past it, which read as export objects left in place: a false failure, never a false pass.

    Raises `OdaDxfAuditError` for an export it cannot audit, such as one holding a handle twice.
    """
    excl = {h.upper() for h in added_handles}
    values = [v for v in map(_handle_value, excl) if v is not None]
    first_new = min(values) if values else None
    seed = _dxf_header_handseed(before_dxf) if first_new is not None else None
    bound = seed if first_new is not None and seed is not None and seed < first_new else first_new
    s0 = _snapshot_dxf_tags(before_dxf, bound)
    s1 = _snapshot_dxf_tags(after_dxf, bound)
    prelude = (
        {h for h in s1["contents"] if (v := _handle_value(h)) is not None and bound <= v < first_new}
        if bound is not None and first_new is not None and bound < first_new
        else set()
    )
    shared = (set(s0["handles"]) & set(s1["handles"])) - excl
    edit_objects = _objects_the_edit_wrote(s0, s1, excl | prelude)

    lw_370_drift = 0
    dict_360_drift = 0
    xdata_drift = 0
    dstyle_lost = 0
    retyped_or_layer = 0
    for h in shared:
        a, b = s0["handles"][h], s1["handles"][h]
        if a["type"] != b["type"] or a["layer"] != b["layer"]:
            retyped_or_layer += 1
        if a["lw_370"] != b["lw_370"]:
            lw_370_drift += 1
        kept_360 = tuple(ref for raw, ref in zip(b["dict_360_raw"], b["dict_360"]) if raw not in edit_objects)
        if a["dict_360"] != kept_360:
            dict_360_drift += 1
        if a["xdata_1001"] != b["xdata_1001"]:
            xdata_drift += 1
        if a["has_dstyle"] and not b["has_dstyle"]:
            dstyle_lost += 1

    # Allow strictly newly added layers at the tail, but existing layer order/names must stay intact
    n0 = len(s0["layers"])
    layers_preserved = s1["layers"][:n0] == s0["layers"]
    lost_seqends = sum((s0["seqends"] - s1["seqends"]).values())
    left_in_place, unexplained = (
        _export_objects_left_in_place(s0, s1, bound, edit_objects) if bound is not None else (0, 0)
    )
    clean = (
        layers_preserved
        and lost_seqends == 0
        and left_in_place == 0
        and unexplained == 0
        and retyped_or_layer == 0
        and lw_370_drift == 0
        and dict_360_drift == 0
        and xdata_drift == 0
        and dstyle_lost == 0
    )
    return {
        "strict_clean": clean,
        "layers_preserved": layers_preserved,
        "lost_seqends": lost_seqends,
        "untouched_retyped_or_layer_drift": retyped_or_layer,
        "code_370_lineweight_drift": lw_370_drift,
        "code_360_dict_drift": dict_360_drift,
        "xdata_1001_drift": xdata_drift,
        "dim_dstyle_lost": dstyle_lost,
        "export_objects_left_in_place": left_in_place,
        "unexplained_new_objects": unexplained,
        "source_handle_bound": f"{bound:X}" if bound is not None else None,
        "edit_prelude_objects": len(prelude),
        "shared_handles_checked": len(shared),
    }
