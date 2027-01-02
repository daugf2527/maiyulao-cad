#!/usr/bin/env python3
"""Core metrics, 4-state honest tallying, 8x8 spatial grid line-art parity, and ODA DXF tag diff.

Enforces project scoring discipline (`TEST_PLAN.md` & `paired-edit-v2/METHOD.md`):
  - 4-state honest ledger: `strict_pass`, `diff`, `refused`, `fail` (all kept in `total` denominator).
  - Refusals (`refused`) and field drifts (`diff`) NEVER count as `strict_pass`.
  - Ratchet check: `fail == 0` AND `strict_pass >= baseline_strict_pass`.
"""
from __future__ import annotations

import ast
import bisect
import hashlib
import io
import math
import os
import shutil
import subprocess
import tempfile
import threading
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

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
def _handle_value(handle: str) -> int | None:
    try:
        return int(handle, 16)
    except ValueError:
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


# Default size limit for an ODA-exported DXF the tag auditor reads; a larger export is recorded as a
# failed audit. The read streams, so the limit bounds the time and snapshot memory of one audit.
# `MAIYULAO_ODA_DXF_MAX_BYTES` overrides it for a run (a byte count; 0 turns the limit off).
MAX_ODA_DXF_BYTES = 256 * 1024 * 1024
ODA_DXF_MAX_BYTES_ENV = "MAIYULAO_ODA_DXF_MAX_BYTES"
_LINEAGE_KEY = "MAIYULAO_LINEAGE_V1"


class OdaDxfAuditError(ValueError):
    """An ODA DXF export the tag auditor cannot read: too large, unreadable, malformed or cut short.

    The callers record the audit as failed for that drawing instead of aborting the whole suite.
    """


def oda_dxf_max_bytes() -> int | None:
    """The size limit for one ODA DXF export: `MAIYULAO_ODA_DXF_MAX_BYTES` when set, else the default.

    0 means no limit (returns None). A value that is not a non-negative integer is an audit error,
    so a typo fails the audit instead of silently falling back to some other limit.
    """
    raw = os.environ.get(ODA_DXF_MAX_BYTES_ENV, "").strip()
    if not raw:
        return MAX_ODA_DXF_BYTES
    try:
        value = int(raw)
    except ValueError:
        value = -1
    if value < 0:
        raise OdaDxfAuditError(f"{ODA_DXF_MAX_BYTES_ENV} must be a non-negative byte count, got {raw!r}")
    return value or None


def _dict_entries(grp: Any) -> list[tuple[str, int, str]]:
    entries: list[tuple[str, int, str]] = []
    pending_key: str | None = None
    for t in grp:
        if t.code == 3:
            pending_key = str(t.value)
        elif pending_key is not None and t.code in {350, 360}:
            entries.append((pending_key, t.code, str(t.value).upper()))
            pending_key = None
    return entries


def _valid_round_trip_dicts(
    candidate_dicts: dict[str, str],
    dict_entries: dict[str, list[tuple[str, int, str]]],
    types: dict[str, str],
    owners: dict[str, str],
) -> dict[str, str]:
    valid: dict[str, str] = {}
    for handle, label in candidate_dicts.items():
        targets = [
            target
            for key, code, target in dict_entries.get(handle, ())
            if key == "ACAD_XREC_ROUNDTRIP" and code in {350, 360}
        ]
        if targets and all(types.get(t) == "XRECORD" and owners.get(t) == handle for t in targets):
            valid[handle] = label
    return valid


class _BoundedBinaryReader(io.BufferedIOBase):
    """Wrap a binary stream so reads never consume past `limit` bytes even if the file grows."""

    def __init__(self, stream: Any, limit: int, path: Path) -> None:
        self._stream = stream
        self._remaining = limit
        self._limit = limit
        self._path = path

    def readable(self) -> bool:
        return True

    def read(self, size: int | None = -1) -> bytes:
        want = self._remaining + 1 if size is None or size < 0 else min(size, self._remaining + 1)
        chunk = self._stream.read(want)
        if len(chunk) > self._remaining:
            raise OdaDxfAuditError(f"ODA DXF export exceeds {self._limit} bytes: {self._path}")
        self._remaining -= len(chunk)
        return chunk

    def read1(self, size: int = -1) -> bytes:
        want = self._remaining + 1 if size < 0 else min(size, self._remaining + 1)
        chunk = self._stream.read1(want) if hasattr(self._stream, "read1") else self._stream.read(want)
        if len(chunk) > self._remaining:
            raise OdaDxfAuditError(f"ODA DXF export exceeds {self._limit} bytes: {self._path}")
        self._remaining -= len(chunk)
        return chunk

    def readline(self, size: int | None = -1) -> bytes:
        want = self._remaining + 1 if size is None or size < 0 else min(size, self._remaining + 1)
        chunk = self._stream.readline(want)
        if len(chunk) > self._remaining:
            raise OdaDxfAuditError(f"ODA DXF export exceeds {self._limit} bytes: {self._path}")
        self._remaining -= len(chunk)
        return chunk


def _content_signature(grp: Any, *, drop_lineage_key: bool = False) -> str:
    tags = []
    skip_next_soft = False
    for t in grp:
        if _is_handle_code(t.code) or t.code == 102:
            if t.code == 350 and skip_next_soft:
                skip_next_soft = False
            continue
        if drop_lineage_key and t.code == 3 and str(t.value) == _LINEAGE_KEY:
            skip_next_soft = True
            continue
        skip_next_soft = False
        tags.append((t.code, str(t.value)))
    return repr(tuple(tags))


def _open_oda_dxf(dxf_path: Path, max_bytes: int | None) -> tuple[Any, Any]:
    """Open an ODA DXF export for a streamed, size-bounded read: `(raw_stream, text_stream)`."""
    raw_stream = dxf_path.open("rb")
    try:
        # Check the size of the opened file, then stream it: the tags are read line by line.
        size = os.fstat(raw_stream.fileno()).st_size
        if max_bytes is not None and size > max_bytes:
            raise OdaDxfAuditError(f"ODA DXF export exceeds {max_bytes} bytes ({size}): {dxf_path}")
        # The reader also stops at the limit if the file grows after the size check; no limit, no wrapper.
        source = raw_stream if max_bytes is None else _BoundedBinaryReader(raw_stream, max_bytes, dxf_path)
        return raw_stream, io.TextIOWrapper(source, encoding="utf-8", errors="surrogateescape")
    except BaseException:
        raw_stream.close()
        raise


def _dxf_header_handseed(dxf_path: Path, *, max_bytes: int | None = MAX_ODA_DXF_BYTES) -> int | None:
    """`$HANDSEED` of a DXF's HEADER section, or None when the export has no usable one.

    Only the HEADER section is read (it comes first), under the same size bound as the tag snapshot.
    """
    try:
        raw_stream, stream = _open_oda_dxf(dxf_path, max_bytes)
        with raw_stream:
            section = None
            pending_name = False
            want_seed = False
            for tag in ascii_tags_loader(stream):
                if tag.code == 0:
                    if section == "HEADER" and tag.value in {"ENDSEC", "SECTION"}:
                        return None
                    pending_name = tag.value == "SECTION"
                    want_seed = False
                    continue
                if pending_name and tag.code == 2:
                    section = str(tag.value)
                    pending_name = False
                    if section != "HEADER":
                        return None
                    continue
                if section != "HEADER":
                    continue
                if tag.code == 9:
                    want_seed = str(tag.value) == "$HANDSEED"
                elif want_seed and tag.code == 5:
                    value = _handle_value(str(tag.value).strip())
                    return value if value is not None and value > 0 else None
    except OSError as exc:
        raise OdaDxfAuditError(f"Cannot read ODA DXF export {dxf_path}: {exc}") from exc
    except DXFStructureError as exc:
        raise OdaDxfAuditError(f"Malformed ODA DXF export {dxf_path}: {exc}") from exc
    return None


# How many drifted handles `oda_strict_compare_pair` details, and how many differing tags per side.
MAX_DRIFT_DETAILS = 50
MAX_DRIFT_TAGS = 8
MAX_DRIFT_VALUE_CHARS = 80


def _signature_diff(handle: str, kind: Any, before: str, after: str) -> dict[str, Any]:
    """What differs between two `_content_signature`s of one handle: the tags only one side holds.

    Both sides holding the same tags in another order is reported as `reordered`.
    """
    a = Counter(ast.literal_eval(before))
    b = Counter(ast.literal_eval(after))

    def side(only: Counter[tuple[int, str]]) -> list[list[Any]]:
        tags = sorted(only.elements())
        return [[code, value[:MAX_DRIFT_VALUE_CHARS]] for code, value in tags[:MAX_DRIFT_TAGS]]

    before_only, after_only = a - b, b - a
    return {
        "handle": handle,
        "type": kind,
        "before_only": side(before_only),
        "after_only": side(after_only),
        "reordered": not before_only and not after_only,
    }


def _snapshot_dxf_tags(
    dxf_path: Path,
    first_new_handle: int | None = None,
    *,
    max_bytes: int | None = MAX_ODA_DXF_BYTES,
) -> dict[str, Any]:
    layers: list[tuple[str | None, str | None]] = []
    seqends: Counter[tuple[str | None, str | None]] = Counter()
    per_handle: dict[str, dict[str, Any]] = {}
    owners: dict[str, str] = {}
    types: dict[str, str] = {}
    seen_handle_values: set[int] = set()
    round_trip_candidates: dict[str, str] = {}
    raw_contents: dict[str, str] = {}
    dict_entries: dict[str, list[tuple[str, int, str]]] = {}
    last = None
    section = None
    # The named objects dictionary is the root dictionary: the first DICTIONARY of OBJECTS, owned by
    # no object (330 is 0 or absent). ODA usually gives it handle C, but that is not guaranteed, and an
    # export without one has no journal key to trust: nothing in it is accepted as a lineage journal.
    nod_handle: str | None = None
    try:
        raw_stream, stream = _open_oda_dxf(dxf_path, max_bytes)
        with raw_stream:
            for grp in group_tags(ascii_tags_loader(stream)):
                last = grp[0].value
                if last == "SECTION":
                    section = str(grp.get_first_value(2, ""))
                handle = str(grp.get_first_value(5, "") or "").upper()
                # The owner is the last 330 before the first subclass; reactors come before it.
                owner = None
                for t in grp:
                    if t.code == 100:
                        break
                    if t.code == 330:
                        owner = str(t.value).upper()
                if nod_handle is None and handle and section == "OBJECTS" and last == "DICTIONARY" and owner in {None, "0"}:
                    nod_handle = handle
                if last == "LAYER":
                    layers.append((handle, str(grp.get_first_value(2, ""))))
                elif last == "SEQEND":
                    seqends[(handle, str(grp.get_first_value(330, "")).upper())] += 1
                if handle and last not in {"SECTION", "ENDSEC", "EOF", "TABLE", "ENDTAB"}:
                    hval = _handle_value(handle)
                    if handle in types or (hval is not None and hval in seen_handle_values):
                        raise OdaDxfAuditError(f"Duplicate DXF handle {handle} in {dxf_path}")
                    types[handle] = str(last)
                    if hval is not None:
                        seen_handle_values.add(hval)
                    lw_370 = tuple(t.value for t in grp if t.code == 370)
                    dict_360 = tuple(str(t.value).upper() for t in grp if t.code == 360)
                    xdata_apps = tuple(str(t.value).upper() for t in grp if t.code == 1001)
                    if owner is not None:
                        owners[handle] = owner
                    keys = sorted(str(t.value) for t in grp if t.code == 3)
                    raw_contents[handle] = _content_signature(grp)
                    # Only the named objects dictionary compares without its journal key (the edit may add
                    # it; losing it is checked on its own); every other object reuses the one signature.
                    content = (
                        _content_signature(grp, drop_lineage_key=True)
                        if last == "DICTIONARY" and handle == nod_handle
                        else raw_contents[handle]
                    )
                    if last == "DICTIONARY":
                        dict_entries[handle] = _dict_entries(grp)
                        if "ACAD_XREC_ROUNDTRIP" in keys:
                            round_trip_candidates[handle] = "+".join(keys)
                    has_dstyle = "ACAD" in xdata_apps and any(str(t.value) == "DSTYLE" for t in grp if t.code == 1000)
                    per_handle[handle] = {
                        "type": last,
                        "layer": grp.get_first_value(8, None),
                        "lw_370": lw_370,
                        "dict_360": dict_360,
                        "xdata_1001": xdata_apps,
                        "has_dstyle": has_dstyle,
                        "content": content,
                    }
    except OSError as exc:
        raise OdaDxfAuditError(f"Cannot read ODA DXF export {dxf_path}: {exc}") from exc
    except DXFStructureError as exc:
        raise OdaDxfAuditError(f"Malformed ODA DXF export {dxf_path}: {exc}") from exc
    if last != "EOF" or not layers:
        raise OdaDxfAuditError(f"Incomplete ODA DXF export: {dxf_path}")
    round_trip = _valid_round_trip_dicts(round_trip_candidates, dict_entries, types, owners)
    # No named objects dictionary means no journal key to trust: the entry list stays empty.
    nod_lineage_entries = [
        (code, target)
        for key, code, target in (dict_entries.get(nod_handle, ()) if nod_handle is not None else ())
        if key == _LINEAGE_KEY
    ]
    nod_lineage_targets = {
        target for code, target in nod_lineage_entries if len(nod_lineage_entries) == 1 and code == 350
    }
    # The export writes objects the DWG lacks, such as the round-trip data of tables, view styles and
    # attributes. It numbers them with the next free handles, so they move with every object an edit
    # adds and an added entity can take the handle one of them had before. No handle from the bound up
    # was in the source DWG (`oda_strict_compare_pair` passes the source's handle seed, or the first
    # handle the edit allocated when the export names no seed below it): leave out such objects and
    # the records they own, and compare what a reference to one points at.
    def made_by_export(handle: str) -> bool:
        value = _handle_value(handle) if first_new_handle is not None else None
        return handle in round_trip or (value is not None and value >= first_new_handle)

    def reference(handle: str) -> str:
        if handle in round_trip:
            return round_trip[handle]
        return f"exported:{raw_contents.get(handle, '?')}" if made_by_export(handle) else handle

    for handle, row in list(per_handle.items()):
        at, seen = handle, set()
        while at in owners and not made_by_export(at) and at not in seen:
            seen.add(at)
            at = owners[at]
        if made_by_export(at):
            del per_handle[handle]
        else:
            row["dict_360"] = tuple(reference(h) for h in row["dict_360"])
    return {
        "layers": layers,
        "seqends": seqends,
        "handles": per_handle,
        "owners": owners,
        "types": types,
        "contents": raw_contents,
        "round_trip": round_trip,
        "nod_handle": nod_handle,
        "nod_present": nod_handle is not None and nod_handle in dict_entries,
        "nod_lineage_entries": nod_lineage_entries,
        "nod_lineage_targets": nod_lineage_targets,
    }


def _reconcile_export_objects(
    s0: dict[str, Any],
    s1: dict[str, Any],
    first_new: int,
    added: set[str],
) -> tuple[int, int]:
    """Verify objects past `first_new` moved cleanly and validate any unmatched `after` objects.

    `first_new` is the lowest handle that was not in the source DWG, and `added` the objects the edit
    made: the handles its receipt lists plus what it allocated before the first of them.

    Returns `(left_in_place, unexpected_after_objects)`:
    - `left_in_place`: how many `s0` objects from `first_new` up failed to reappear in `s1` in order
      at a strictly higher handle with identical content.
    - `unexpected_after_objects`: how many unmatched `s1` objects from `first_new` up lack valid
      structural provenance (owned by an added entity, owned by an `ACAD_XREC_ROUNDTRIP` dictionary,
      or a soft-pointed `MAIYULAO_LINEAGE_V1` XRECORD under the named objects dictionary; an export
      with no named objects dictionary has no such XRECORD).
    """

    def past(snapshot: dict[str, Any]) -> list[tuple[int, str]]:
        rows = ((_handle_value(h), h) for h in snapshot["contents"])
        return sorted((v, h) for v, h in rows if v is not None and v >= first_new)

    def has_ancestor(handle: str, roots: set[str], owners: dict[str, str]) -> bool:
        at, seen = handle, set()
        while at not in roots and at in owners and at not in seen:
            seen.add(at)
            at = owners[at]
        return at in roots

    round_trip_roots = set(s1["round_trip"])
    after = [(v, h) for v, h in past(s1) if not has_ancestor(h, added, s1["owners"])]
    values = [v for v, _ in after]
    by_content: dict[str, list[int]] = {}
    for i, (_, h) in enumerate(after):
        by_content.setdefault(s1["contents"][h], []).append(i)
    misplaced, at = 0, 0
    matched_after: set[str] = set()
    for v0, h0 in past(s0):
        slots = by_content.get(s0["contents"][h0], [])
        k = bisect.bisect_left(slots, max(at, bisect.bisect_right(values, v0)))
        if k == len(slots):
            misplaced += 1
        else:
            slot = slots[k]
            matched_after.add(after[slot][1])
            at = slot + 1
    unexpected = 0
    for _, h in after:
        if h in matched_after:
            continue
        in_round_trip = (h in round_trip_roots) or (
            s1["types"].get(h) == "XRECORD" and has_ancestor(h, round_trip_roots, s1["owners"])
        )
        if in_round_trip:
            continue
        is_lineage = (
            s1["nod_present"]
            and s1["nod_lineage_entries"] == [(350, h)]
            and s1["types"].get(h) == "XRECORD"
            and s1["owners"].get(h) == s1["nod_handle"]
        )
        if not is_lineage:
            unexpected += 1
    return misplaced, unexpected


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
    counts the objects past it that kept their handle or changed, and `unexpected_after_objects`
    counts extra `after` objects that lack verified structural provenance. The before export's
    `$HANDSEED` lowers that bound when it is below the first added handle, and the `after` objects
    between the two are the edit's own (`edit_prelude_objects`); `source_handle_bound` is the bound
    used. `untouched_geometry_drift_details` lists, per drifted handle (at most `MAX_DRIFT_DETAILS`),
    the content tags only one side holds. `nod_lineage_key_lost`
    is 1 when the named objects dictionary listed `MAIYULAO_LINEAGE_V1` before and no longer does;
    `lineage_entry_drift` is 1 for that and for a duplicated, hard-pointer or redirected entry.
    Each export's size is bounded by `oda_dxf_max_bytes()`.
    """
    excl = {h.upper() for h in added_handles}
    values = [v for v in map(_handle_value, excl) if v is not None]
    first_new = min(values) if values else None
    limit = oda_dxf_max_bytes()
    # The edit can allocate handles before its first add (the text styles, dimension styles and
    # linetypes of `apply_edit_prelude`), and the export numbers its own objects from the source's
    # handle seed. So the before export's `$HANDSEED`, when below the first added handle, is the
    # bound instead: nothing at or above it was in the source DWG. A seed set too low leaves source
    # objects in place past it, which read as export objects left in place: a false failure, never a
    # false pass. Without a seed below it the first added handle stays the bound.
    seed = _dxf_header_handseed(before_dxf, max_bytes=limit) if first_new is not None else None
    bound = seed if first_new is not None and seed is not None and seed < first_new else first_new
    s0 = _snapshot_dxf_tags(before_dxf, bound, max_bytes=limit)
    s1 = _snapshot_dxf_tags(after_dxf, bound, max_bytes=limit)
    # Every `after` object from the bound to the first added handle is one the edit allocated before
    # its first add (the export numbers its own past every handle of the edited DWG).
    prelude = (
        {h for h in s1["contents"] if (v := _handle_value(h)) is not None and bound <= v < first_new}
        if bound is not None and first_new is not None and bound < first_new
        else set()
    )
    edit_made = excl | prelude
    before_handles = set(s0["handles"]) - excl
    after_handles = set(s1["handles"]) - excl
    shared = before_handles & after_handles
    deleted_handles = len(before_handles - after_handles)
    lineage_handles = s0["nod_lineage_targets"] & s1["nod_lineage_targets"]
    # The dictionary's own content leaves the journal key out on both sides, so a key the edit dropped
    # is reported here rather than passing as an unchanged dictionary.
    s0_lineage = s0["nod_lineage_entries"]
    s1_lineage = s1["nod_lineage_entries"]
    nod_lineage_key_lost = int(bool(s0_lineage) and not s1_lineage)
    # Besides a lost key: a duplicated or hard-pointer key, or one now pointing at another XRECORD.
    lineage_drift = int(
        len(s1_lineage) > 1
        or any(code != 350 for code, _ in s1_lineage)
        or (bool(s0_lineage) and s0_lineage != s1_lineage)
    )

    lw_370_drift = 0
    dict_360_drift = 0
    xdata_drift = 0
    dstyle_lost = 0
    retyped_or_layer = 0
    geometry_drift = 0
    geometry_drift_details: list[dict[str, Any]] = []
    for h in sorted(shared, key=lambda x: (_handle_value(x) is None, _handle_value(x) or 0, x)):
        a, b = s0["handles"][h], s1["handles"][h]
        if a["type"] != b["type"] or a["layer"] != b["layer"]:
            retyped_or_layer += 1
        if a["lw_370"] != b["lw_370"]:
            lw_370_drift += 1
        if a["dict_360"] != b["dict_360"]:
            dict_360_drift += 1
        if a["xdata_1001"] != b["xdata_1001"]:
            xdata_drift += 1
        if a["has_dstyle"] and not b["has_dstyle"]:
            dstyle_lost += 1
        if h not in lineage_handles and a["content"] != b["content"]:
            geometry_drift += 1
            if len(geometry_drift_details) < MAX_DRIFT_DETAILS:
                geometry_drift_details.append(_signature_diff(h, b["type"], a["content"], b["content"]))

    # Allow strictly newly added layers at the tail, but existing layer order/names must stay intact
    n0 = len(s0["layers"])
    layers_preserved = s1["layers"][:n0] == s0["layers"]
    lost_seqends = sum((s0["seqends"] - s1["seqends"]).values())
    left_in_place, unexpected_after = (
        _reconcile_export_objects(s0, s1, bound, edit_made) if bound is not None else (0, 0)
    )
    clean = (
        layers_preserved
        and lost_seqends == 0
        and deleted_handles == 0
        and left_in_place == 0
        and unexpected_after == 0
        and nod_lineage_key_lost == 0
        and lineage_drift == 0
        and retyped_or_layer == 0
        and lw_370_drift == 0
        and dict_360_drift == 0
        and xdata_drift == 0
        and dstyle_lost == 0
        and geometry_drift == 0
    )
    return {
        "strict_clean": clean,
        "layers_preserved": layers_preserved,
        "lost_seqends": lost_seqends,
        "deleted_handles": deleted_handles,
        "untouched_retyped_or_layer_drift": retyped_or_layer,
        "untouched_geometry_drift": geometry_drift,
        "untouched_geometry_drift_details": geometry_drift_details,
        "lineage_entry_drift": lineage_drift,
        "code_370_lineweight_drift": lw_370_drift,
        "code_360_dict_drift": dict_360_drift,
        "xdata_1001_drift": xdata_drift,
        "dim_dstyle_lost": dstyle_lost,
        "export_objects_left_in_place": left_in_place,
        "unexpected_after_objects": unexpected_after,
        "nod_lineage_key_lost": nod_lineage_key_lost,
        "shared_handles_checked": len(shared),
        "source_handle_bound": f"{bound:X}" if bound is not None else None,
        "edit_prelude_objects": len(prelude),
    }
