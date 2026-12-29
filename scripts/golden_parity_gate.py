#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Golden parity gate for maiyulao-cad across versions (v8.0.2 baseline vs v9.0+).

Subcommands:
  freeze: Run inspect, render (JPEG crop, SVG, PDF), query, and loops across target drawings,
          saving baseline renders, labels, and invariant snapshots into <baseline_dir>.
  verify: Re-run the same commands with a candidate binary, compute pure PIL+numpy
          windowed grayscale SSIM (win=7), verify all structural/geometric invariants,
          emit a Markdown summary table + optional JSON report, and exit 0 on pass
          or 1 on any regression.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import shutil
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

import numpy as np
from PIL import Image


sys.path.insert(0, str(Path(__file__).resolve().parent / "eval"))
import common

DEFAULT_BIN = common.cad_bin()
SSIM_WIN = 7
SSIM_C1 = (0.01 * 255.0) ** 2
SSIM_C2 = (0.03 * 255.0) ** 2


def compute_ssim(img_a: Path | np.ndarray, img_b: Path | np.ndarray, win: int = SSIM_WIN) -> float:
    """Compute windowed grayscale SSIM using pure PIL + numpy (no scikit-image).

    Uses an exact 2-pass 1D sliding box window of size `win` (default 7),
    C1 = (0.01 * 255)^2, C2 = (0.03 * 255)^2.
    """
    arr_a = _load_gray_f64(img_a)
    arr_b = _load_gray_f64(img_b)

    if arr_a.shape != arr_b.shape:
        return 0.0
    if np.array_equal(arr_a, arr_b):
        return 1.0

    h, w = arr_a.shape
    eff_win = min(win, h, w)
    if eff_win < 1:
        return 0.0

    def box_mean(arr: np.ndarray) -> np.ndarray:
        pad0 = np.pad(arr, ((1, 0), (0, 0)), mode="constant", constant_values=0.0)
        cs0 = pad0.cumsum(axis=0)
        s0 = cs0[eff_win:, :] - cs0[:-eff_win, :]
        pad1 = np.pad(s0, ((0, 0), (1, 0)), mode="constant", constant_values=0.0)
        cs1 = pad1.cumsum(axis=1)
        s1 = cs1[:, eff_win:] - cs1[:, :-eff_win]
        return s1 / float(eff_win * eff_win)

    mu1 = box_mean(arr_a)
    mu2 = box_mean(arr_b)
    mu1_sq = mu1 * mu1
    mu2_sq = mu2 * mu2
    mu1_mu2 = mu1 * mu2

    sigma1_sq = np.maximum(box_mean(arr_a * arr_a) - mu1_sq, 0.0)
    sigma2_sq = np.maximum(box_mean(arr_b * arr_b) - mu2_sq, 0.0)
    sigma12 = box_mean(arr_a * arr_b) - mu1_mu2

    num = (2.0 * mu1_mu2 + SSIM_C1) * (2.0 * sigma12 + SSIM_C2)
    den = (mu1_sq + mu2_sq + SSIM_C1) * (sigma1_sq + sigma2_sq + SSIM_C2)
    return float(np.mean(num / den))


def _load_gray_f64(src: Path | np.ndarray) -> np.ndarray:
    if isinstance(src, np.ndarray):
        if src.ndim == 3:
            # Standard luminance weights if an RGB array is passed directly
            return np.asarray(Image.fromarray(src).convert("L"), dtype=np.float64)
        return src.astype(np.float64)
    with Image.open(src) as im:
        return np.asarray(im.convert("L"), dtype=np.float64)


def _slug_for_path(path: Path, index: int) -> str:
    digest = hashlib.sha1(str(path).encode("utf-8")).hexdigest()[:8]
    safe_stem = "".join(c if (c.isalnum() or c in "-_") else "_" for c in path.stem)[:48]
    return f"{index:03d}_{safe_stem}_{digest}"


def collect_corpus_files(
    explicit_files: list[Path],
    corpus_dir: Path | None,
    max_corpus: int,
) -> list[Path]:
    """Resolve explicit files and optionally add up to `max_corpus` files from `corpus_dir`."""
    selected: list[Path] = []
    seen: set[Path] = set()

    for fpath in explicit_files:
        rp = fpath.expanduser().resolve()
        if not rp.is_file():
            raise FileNotFoundError(f"Drawing file not found: {fpath}")
        if rp not in seen:
            seen.add(rp)
            selected.append(rp)

    if corpus_dir is not None and max_corpus > 0:
        croot = corpus_dir.expanduser().resolve()
        if not croot.is_dir():
            raise FileNotFoundError(f"Corpus directory not found: {corpus_dir}")
        candidates: list[tuple[int, Path]] = []
        for p in sorted(croot.rglob("*")):
            if not p.is_file() or p.suffix.lower() not in (".dwg", ".dxf"):
                continue
            rp = p.resolve()
            if rp in seen:
                continue
            sz = rp.stat().st_size
            if sz <= 0:
                continue
            candidates.append((sz, rp))
        # Sort by file size ascending so small/medium standard drawings are prioritized
        candidates.sort(key=lambda item: (item[0], str(item[1])))
        added = 0
        for _, rp in candidates:
            if added >= max_corpus:
                break
            seen.add(rp)
            selected.append(rp)
            added += 1

    if not selected:
        raise ValueError("No drawing files selected (provide --files and/or --corpus-dir).")
    return selected


def _run_json_cmd(cmd: list[str], timeout_s: int) -> tuple[bool, dict[str, Any], str]:
    """Run a maiyulao-cad CLI command and parse JSON stdout."""
    try:
        proc = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            timeout=timeout_s,
            check=False,
        )
    except subprocess.TimeoutExpired:
        return False, {}, f"timeout after {timeout_s}s: {' '.join(cmd)}"
    except OSError as exc:
        return False, {}, f"exec error: {exc}"

    stdout = proc.stdout.strip()
    stderr = proc.stderr.strip()
    if proc.returncode != 0:
        return False, {}, f"rc={proc.returncode} stderr={stderr[:300]} stdout={stdout[:200]}"
    try:
        payload = json.loads(stdout)
    except json.JSONDecodeError as exc:
        return False, {}, f"invalid JSON ({exc}): {stdout[:250]}"
    return True, payload, ""


def _extract_bbox(raw_bbox: Any) -> dict[str, float] | None:
    if not isinstance(raw_bbox, dict):
        return None
    keys = ("xmin", "ymin", "xmax", "ymax", "width", "height")
    out: dict[str, float] = {}
    for k in keys:
        if k in raw_bbox and raw_bbox[k] is not None:
            out[k] = float(raw_bbox[k])
    return out or None


def measure_drawing(
    bin_path: str,
    drawing_path: Path,
    artifact_dir: Path,
    slug: str,
    save_artifacts: bool,
    timeout_s: int = 120,
) -> dict[str, Any]:
    """Run inspect, render (JPEG crop, SVG, PDF), query, and loops on one drawing and collect metrics.

    The retired legacy `crop` / `svg` / `pdf` verbs are all served by the canonical
    output-polymorphic `render` primitive, routed by the `-o` extension. The manifest keeps
    the historical `crop` / `svg` / `pdf` record keys so previously frozen baselines stay
    comparable.
    """
    t0 = time.perf_counter()
    renders_dir = artifact_dir / "renders"
    labels_dir = artifact_dir / "labels"
    exports_dir = artifact_dir / "exports"
    renders_dir.mkdir(parents=True, exist_ok=True)
    labels_dir.mkdir(parents=True, exist_ok=True)
    exports_dir.mkdir(parents=True, exist_ok=True)

    jpg_path = renders_dir / f"{slug}.jpg"
    lbl_path = labels_dir / f"{slug}.labels.json"
    svg_path = exports_dir / f"{slug}.svg"
    pdf_path = exports_dir / f"{slug}.pdf"

    record: dict[str, Any] = {
        "slug": slug,
        "name": drawing_path.name,
        "path": str(drawing_path),
        "size_bytes": drawing_path.stat().st_size,
        "ok": True,
        "errors": [],
    }

    # 1. inspect --json
    ok_ins, ins_raw, err_ins = _run_json_cmd(
        [bin_path, "inspect", str(drawing_path), "--json"], timeout_s
    )
    if not ok_ins:
        record["ok"] = False
        record["errors"].append(f"inspect: {err_ins}")
        record["inspect"] = {"ok": False, "error": err_ins}
    else:
        ins = ins_raw.get("inspect", ins_raw)
        grid_total = ins.get("grid_tables_total")
        if grid_total is None:
            grid_total = len(ins.get("grid_tables") or [])
        record["inspect"] = {
            "ok": bool(ins.get("ok", True)),
            "visible_entities": int(ins.get("visible_entities") or 0),
            "texts_total": int(ins.get("texts_total") or 0),
            "dims_total": int(ins.get("dims_total") or 0),
            "native_tables_count": len(ins.get("native_tables") or []),
            "grid_tables_count": int(grid_total),
            "active_layout": ins.get("active_layout"),
            "bbox": _extract_bbox(ins.get("bbox")),
        }

    # 2. render -o <jpg> --max-px 960 --max-kb 120 --labels-json <lbl.json> --json
    ok_crop, crop_raw, err_crop = _run_json_cmd(
        [
            bin_path,
            "render",
            str(drawing_path),
            "-o",
            str(jpg_path),
            "--max-px",
            "960",
            "--max-kb",
            "120",
            "--labels-json",
            str(lbl_path),
            "--json",
        ],
        timeout_s,
    )
    if not ok_crop or not jpg_path.is_file():
        msg = err_crop or "crop output JPG missing"
        record["ok"] = False
        record["errors"].append(f"crop: {msg}")
        record["crop"] = {"ok": False, "error": msg}
    else:
        lbl_meta = crop_raw.get("labels_json") or {}
        lbl_count = lbl_meta.get("label_count")
        if lbl_count is None and lbl_path.is_file():
            try:
                lbl_data = json.loads(lbl_path.read_text(encoding="utf-8"))
                lbl_count = lbl_data.get("label_count", len(lbl_data.get("labels") or []))
            except Exception:
                lbl_count = 0
        record["crop"] = {
            "ok": bool(crop_raw.get("ok", True)),
            "jpg_rel": f"renders/{jpg_path.name}",
            "labels_rel": f"labels/{lbl_path.name}",
            "labels_count": int(lbl_count or 0),
            "width": int(crop_raw.get("width") or 0),
            "height": int(crop_raw.get("height") or 0),
            "size_kb": float(crop_raw.get("size_kb") or 0.0),
            "drawn_primitives": int(crop_raw.get("drawn_primitives") or 0),
            "text_drawn": int(crop_raw.get("text_drawn") or 0),
        }

    # 3. render -o <svg> --json
    ok_svg, svg_raw, err_svg = _run_json_cmd(
        [bin_path, "render", str(drawing_path), "-o", str(svg_path), "--json"], timeout_s
    )
    if not ok_svg or not svg_path.is_file():
        msg = err_svg or "svg output missing"
        record["ok"] = False
        record["errors"].append(f"svg: {msg}")
        record["svg"] = {"ok": False, "error": msg}
    else:
        record["svg"] = {
            "ok": bool(svg_raw.get("ok", True)),
            "elements_written": int(svg_raw.get("elements_written") or 0),
            "text_elements": int(svg_raw.get("text_elements") or 0),
        }

    # 4. render -o <pdf> --json
    ok_pdf, pdf_raw, err_pdf = _run_json_cmd(
        [bin_path, "render", str(drawing_path), "-o", str(pdf_path), "--json"], timeout_s
    )
    if not ok_pdf or not pdf_path.is_file():
        msg = err_pdf or "pdf output missing"
        record["ok"] = False
        record["errors"].append(f"pdf: {msg}")
        record["pdf"] = {"ok": False, "error": msg}
    else:
        pages = pdf_raw.get("pages") or []
        page_count = pdf_raw.get("total_pages")
        if page_count is None:
            page_count = len(pages)
        drawn_prims = sum(int(p.get("drawn_primitives") or 0) for p in pages)
        record["pdf"] = {
            "ok": bool(pdf_raw.get("ok", True)),
            "page_count": int(page_count or 0),
            "drawn_primitives": int(drawn_prims),
        }

    # 5. query --json
    ok_q, q_raw, err_q = _run_json_cmd(
        [bin_path, "query", str(drawing_path), "--json"], timeout_s
    )
    if not ok_q:
        record["ok"] = False
        record["errors"].append(f"query: {err_q}")
        record["query"] = {"ok": False, "error": err_q}
    else:
        record["query"] = {
            "ok": bool(q_raw.get("ok", True)),
            "total": int(q_raw.get("total") or 0),
        }

    # 6. loops --json
    ok_lp, lp_raw, err_lp = _run_json_cmd(
        [bin_path, "measure", str(drawing_path), "--loops", "--json"], timeout_s
    )
    if ok_lp:
        try:
            common.quantity(lp_raw, "total_net_area")
        except ValueError as exc:
            ok_lp, err_lp = False, str(exc)
    if not ok_lp:
        record["ok"] = False
        record["errors"].append(f"loops: {err_lp}")
        record["loops"] = {"ok": False, "error": err_lp}
    else:
        record["loops"] = {
            "ok": bool(lp_raw.get("ok", True)),
            "total": int(lp_raw.get("total") or 0),
            "total_net_area": lp_raw["total_net_area"],
        }

    if not save_artifacts:
        # Clean up large SVG/PDF artifacts during verify after metrics are recorded
        svg_path.unlink(missing_ok=True)
        pdf_path.unlink(missing_ok=True)

    record["elapsed_s"] = round(time.perf_counter() - t0, 3)
    return record


def _bin_version(bin_path: str) -> str:
    try:
        proc = subprocess.run([bin_path, "--version"], capture_output=True, text=True, timeout=10)
        return proc.stdout.strip() or proc.stderr.strip() or "unknown"
    except Exception:
        return "unknown"


def freeze_baseline(
    bin_path: str,
    out_dir: Path,
    files: list[Path],
    corpus_dir: Path | None = None,
    max_corpus: int = 30,
    timeout_s: int = 120,
) -> dict[str, Any]:
    """Freeze a golden baseline snapshot into `out_dir`."""
    selected = collect_corpus_files(files, corpus_dir, max_corpus)
    out_dir = out_dir.expanduser().resolve()
    out_dir.mkdir(parents=True, exist_ok=True)

    entries: list[dict[str, Any]] = []
    for idx, fpath in enumerate(selected):
        slug = _slug_for_path(fpath, idx)
        rec = measure_drawing(
            bin_path=bin_path,
            drawing_path=fpath,
            artifact_dir=out_dir,
            slug=slug,
            save_artifacts=True,
            timeout_s=timeout_s,
        )
        entries.append(rec)

    manifest = {
        "schema_version": 1,
        "created_at": datetime.now(timezone.utc).isoformat(),
        "bin_path": str(bin_path),
        "bin_version": _bin_version(bin_path),
        "total_files": len(entries),
        "entries": entries,
    }
    manifest_path = out_dir / "manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2, ensure_ascii=False), encoding="utf-8")
    return manifest


def _approx_equal(a: float, b: float, rel_tol: float = 1e-4, abs_tol: float = 1e-3) -> bool:
    return math.isclose(a, b, rel_tol=rel_tol, abs_tol=abs_tol)


def _compare_entry(
    base: dict[str, Any],
    cand: dict[str, Any],
    baseline_dir: Path,
    cand_dir: Path,
    min_ssim: float,
    allow_improved: bool,
) -> dict[str, Any]:
    """Compare one candidate drawing measurement against its frozen baseline."""
    diffs: list[str] = []
    notes: list[str] = []
    ssim_val: float | None = None

    # 1. Visual SSIM check
    base_crop = base.get("crop") or {}
    cand_crop = cand.get("crop") or {}
    if base_crop.get("ok"):
        if not cand_crop.get("ok"):
            diffs.append(f"crop failed: {cand_crop.get('error', 'unknown')}")
        else:
            base_jpg = baseline_dir / base_crop["jpg_rel"]
            cand_jpg = cand_dir / cand_crop["jpg_rel"]
            ssim_val = compute_ssim(base_jpg, cand_jpg, win=SSIM_WIN)
            if ssim_val < min_ssim:
                msg = f"SSIM={ssim_val:.4f} < {min_ssim:.4f}"
                if allow_improved:
                    notes.append(f"allowed_improved({msg})")
                else:
                    diffs.append(msg)
            # Labels count check
            b_lbl = int(base_crop.get("labels_count") or 0)
            c_lbl = int(cand_crop.get("labels_count") or 0)
            if c_lbl != b_lbl:
                if allow_improved and c_lbl >= b_lbl:
                    notes.append(f"labels_count {b_lbl}->{c_lbl}")
                else:
                    diffs.append(f"crop.labels_count {b_lbl} != {c_lbl}")

    # 2. inspect invariants
    base_ins = base.get("inspect") or {}
    cand_ins = cand.get("inspect") or {}
    if base_ins.get("ok"):
        if not cand_ins.get("ok"):
            diffs.append(f"inspect failed: {cand_ins.get('error', 'unknown')}")
        else:
            if base_ins.get("active_layout") != cand_ins.get("active_layout"):
                diffs.append(
                    f"active_layout {base_ins.get('active_layout')} != {cand_ins.get('active_layout')}"
                )
            for key in (
                "visible_entities",
                "texts_total",
                "dims_total",
                "native_tables_count",
                "grid_tables_count",
            ):
                bv = int(base_ins.get(key) or 0)
                cv = int(cand_ins.get(key) or 0)
                if cv != bv:
                    if allow_improved and cv >= bv:
                        notes.append(f"inspect.{key} {bv}->{cv}")
                    else:
                        diffs.append(f"inspect.{key} {bv} != {cv}")

            b_bb = base_ins.get("bbox")
            c_bb = cand_ins.get("bbox")
            if (b_bb is None) != (c_bb is None):
                diffs.append(f"inspect.bbox presence mismatch: {b_bb} vs {c_bb}")
            elif b_bb is not None and c_bb is not None:
                for coord in ("xmin", "ymin", "xmax", "ymax"):
                    if coord in b_bb and coord in c_bb:
                        if not _approx_equal(float(b_bb[coord]), float(c_bb[coord])):
                            msg = f"bbox.{coord} {b_bb[coord]:.3f}!={c_bb[coord]:.3f}"
                            if allow_improved:
                                notes.append(f"allowed_improved({msg})")
                            else:
                                diffs.append(msg)

    # 3. query invariants
    base_q = base.get("query") or {}
    cand_q = cand.get("query") or {}
    if base_q.get("ok"):
        if not cand_q.get("ok"):
            diffs.append(f"query failed: {cand_q.get('error', 'unknown')}")
        else:
            bq = int(base_q.get("total") or 0)
            cq = int(cand_q.get("total") or 0)
            if cq != bq:
                if allow_improved and cq >= bq:
                    notes.append(f"query.total {bq}->{cq}")
                else:
                    diffs.append(f"query.total {bq} != {cq}")

    # 4. loops invariants
    base_lp = base.get("loops") or {}
    cand_lp = cand.get("loops") or {}
    if base_lp.get("ok"):
        if not cand_lp.get("ok"):
            diffs.append(f"loops failed: {cand_lp.get('error', 'unknown')}")
        else:
            bl = int(base_lp.get("total") or 0)
            cl = int(cand_lp.get("total") or 0)
            if cl != bl:
                if allow_improved and cl >= bl:
                    notes.append(f"loops.total {bl}->{cl}")
                else:
                    diffs.append(f"loops.total {bl} != {cl}")
            try:
                ba = common.quantity(base_lp, "total_net_area")
                ca = common.quantity(cand_lp, "total_net_area")
            except ValueError as exc:
                diffs.append(str(exc))
            else:
                if not _approx_equal(ba, ca):
                    diffs.append(f"loops.total_net_area {ba:.4f} != {ca:.4f}")

    # 5. svg invariants
    base_svg = base.get("svg") or {}
    cand_svg = cand.get("svg") or {}
    if base_svg.get("ok"):
        if not cand_svg.get("ok"):
            diffs.append(f"svg failed: {cand_svg.get('error', 'unknown')}")
        else:
            for key in ("elements_written", "text_elements"):
                bv = int(base_svg.get(key) or 0)
                cv = int(cand_svg.get(key) or 0)
                if cv != bv:
                    if allow_improved and cv >= bv:
                        notes.append(f"svg.{key} {bv}->{cv}")
                    else:
                        diffs.append(f"svg.{key} {bv} != {cv}")

    # 6. pdf invariants
    base_pdf = base.get("pdf") or {}
    cand_pdf = cand.get("pdf") or {}
    if base_pdf.get("ok"):
        if not cand_pdf.get("ok"):
            diffs.append(f"pdf failed: {cand_pdf.get('error', 'unknown')}")
        else:
            for key in ("page_count", "drawn_primitives"):
                bv = int(base_pdf.get(key) or 0)
                cv = int(cand_pdf.get(key) or 0)
                if cv != bv:
                    if allow_improved and cv >= bv:
                        notes.append(f"pdf.{key} {bv}->{cv}")
                    else:
                        diffs.append(f"pdf.{key} {bv} != {cv}")

    passed = len(diffs) == 0
    return {
        "slug": base["slug"],
        "name": base["name"],
        "path": base["path"],
        "passed": passed,
        "allow_improved": allow_improved,
        "ssim": round(ssim_val, 6) if ssim_val is not None else None,
        "diffs": diffs,
        "notes": notes,
        "baseline_inspect": base_ins,
        "candidate_inspect": cand_ins,
        "elapsed_s": cand.get("elapsed_s", 0.0),
    }


def verify_baseline(
    bin_path: str,
    baseline_dir: Path,
    min_ssim: float = 0.990,
    allow_improved: list[str] | None = None,
    report_path: Path | None = None,
    timeout_s: int = 120,
) -> dict[str, Any]:
    """Verify candidate binary against a frozen baseline directory."""
    baseline_dir = baseline_dir.expanduser().resolve()
    manifest_path = baseline_dir / "manifest.json"
    if not manifest_path.is_file():
        raise FileNotFoundError(f"Baseline manifest not found: {manifest_path}")

    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    allow_set = {a.strip() for a in (allow_improved or []) if a.strip()}

    results: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory(prefix="golden_verify_") as tmp:
        cand_dir = Path(tmp)
        for base_entry in manifest.get("entries", []):
            fpath = Path(base_entry["path"])
            slug = base_entry["slug"]
            is_allowed = (
                base_entry["name"] in allow_set
                or slug in allow_set
                or str(fpath) in allow_set
            )
            if not fpath.is_file():
                results.append({
                    "slug": slug,
                    "name": base_entry["name"],
                    "path": str(fpath),
                    "passed": False,
                    "allow_improved": is_allowed,
                    "ssim": None,
                    "diffs": [f"source file missing: {fpath}"],
                    "notes": [],
                    "elapsed_s": 0.0,
                })
                continue

            cand_entry = measure_drawing(
                bin_path=bin_path,
                drawing_path=fpath,
                artifact_dir=cand_dir,
                slug=slug,
                save_artifacts=False,
                timeout_s=timeout_s,
            )
            cmp_rec = _compare_entry(
                base=base_entry,
                cand=cand_entry,
                baseline_dir=baseline_dir,
                cand_dir=cand_dir,
                min_ssim=min_ssim,
                allow_improved=is_allowed,
            )
            results.append(cmp_rec)

    passed_count = sum(1 for r in results if r["passed"])
    total_count = len(results)
    ssims = [r["ssim"] for r in results if r["ssim"] is not None]
    report = {
        "schema_version": 1,
        "verified_at": datetime.now(timezone.utc).isoformat(),
        "baseline_dir": str(baseline_dir),
        "baseline_bin": manifest.get("bin_version"),
        "candidate_bin": str(bin_path),
        "candidate_version": _bin_version(bin_path),
        "min_ssim": min_ssim,
        "all_passed": passed_count == total_count and total_count > 0,
        "passed_count": passed_count,
        "failed_count": total_count - passed_count,
        "total_count": total_count,
        "min_observed_ssim": min(ssims) if ssims else None,
        "mean_observed_ssim": round(sum(ssims) / len(ssims), 6) if ssims else None,
        "results": results,
    }

    if report_path is not None:
        rp = report_path.expanduser().resolve()
        rp.parent.mkdir(parents=True, exist_ok=True)
        rp.write_text(json.dumps(report, indent=2, ensure_ascii=False), encoding="utf-8")

    return report


def format_summary_table(report: dict[str, Any]) -> str:
    """Format a Markdown/text summary table for verification output."""
    lines = [
        "# Golden Parity Gate Report",
        f"- Candidate: `{report['candidate_bin']}` ({report['candidate_version']})",
        f"- Baseline : `{report['baseline_dir']}` ({report['baseline_bin']})",
        f"- Result   : **{report['passed_count']}/{report['total_count']} passed** "
        f"(min_ssim={report['min_ssim']:.3f}, observed_min={report['min_observed_ssim']})",
        "",
        "| Status | File | SSIM | Ents | Texts | Dims | Notes / Diffs |",
        "|---|---|---:|---:|---:|---:|---|",
    ]
    for r in report["results"]:
        status = "PASS" if r["passed"] else "FAIL"
        ssim_str = f"{r['ssim']:.4f}" if r["ssim"] is not None else "N/A"
        ci = r.get("candidate_inspect") or {}
        ents = ci.get("visible_entities", "-")
        texts = ci.get("texts_total", "-")
        dims = ci.get("dims_total", "-")
        details = "; ".join(r["diffs"] + r["notes"]) if (r["diffs"] or r["notes"]) else "exact parity"
        lines.append(f"| {status} | {r['name']} | {ssim_str} | {ents} | {texts} | {dims} | {details} |")
    return "\n".join(lines)


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Golden parity gate for maiyulao-cad.")
    sub = parser.add_subparsers(dest="command", required=True)

    p_freeze = sub.add_parser("freeze", help="Freeze baseline snapshots for target drawings.")
    p_freeze.add_argument("--bin", default=DEFAULT_BIN, help="Path to baseline maiyulao-cad binary")
    p_freeze.add_argument("--out", required=True, type=Path, help="Output baseline directory")
    p_freeze.add_argument("--files", nargs="*", type=Path, default=[], help="Explicit drawing files")
    p_freeze.add_argument("--corpus-dir", type=Path, default=None, help="Optional public corpus dir")
    p_freeze.add_argument("--max-corpus", type=int, default=30, help="Max corpus drawings to include")
    p_freeze.add_argument("--timeout", type=int, default=120, help="Timeout per command (seconds)")

    p_verify = sub.add_parser("verify", help="Verify candidate binary against frozen baseline.")
    p_verify.add_argument("--bin", required=True, help="Path to candidate maiyulao-cad binary")
    p_verify.add_argument("--baseline", required=True, type=Path, help="Baseline directory")
    p_verify.add_argument("--min-ssim", type=float, default=0.990, help="Minimum required SSIM")
    p_verify.add_argument("--report", type=Path, default=None, help="Optional JSON report path")
    p_verify.add_argument(
        "--allow-improved",
        action="extend",
        nargs="+",
        default=[],
        help="Filename(s) or slug(s) allowed to diverge due to intentional visual/semantic fixes",
    )
    p_verify.add_argument("--timeout", type=int, default=120, help="Timeout per command (seconds)")
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(argv)

    if args.command == "freeze":
        manifest = freeze_baseline(
            bin_path=args.bin,
            out_dir=args.out,
            files=args.files,
            corpus_dir=args.corpus_dir,
            max_corpus=args.max_corpus,
            timeout_s=args.timeout,
        )
        ok_cnt = sum(1 for e in manifest["entries"] if e["ok"])
        print(
            f"Frozen {manifest['total_files']} drawings ({ok_cnt} all-commands ok) "
            f"into {args.out} (bin={manifest['bin_version']})"
        )
        for e in manifest["entries"]:
            flag = "OK" if e["ok"] else f"WARN({'; '.join(e['errors'])})"
            print(f"  - {e['name']} [{e['slug']}]: {flag} ({e['elapsed_s']}s)")
        return 0

    if args.command == "verify":
        report = verify_baseline(
            bin_path=args.bin,
            baseline_dir=args.baseline,
            min_ssim=args.min_ssim,
            allow_improved=args.allow_improved,
            report_path=args.report,
            timeout_s=args.timeout,
        )
        print(format_summary_table(report))
        return 0 if report["all_passed"] else 1

    return 2


if __name__ == "__main__":
    raise SystemExit(main())
