#!/usr/bin/env python3
"""Generic visual layout, collision, alignment, and differential auditor for CAD drawings.

Supports three modes:
- ``audit-labels``: Inspect label JSON outputs (with optional reference JSON) using only stdlib.
- ``self-audit``  : Render a single drawing with ``--labels-json`` and detect overflow/collision/giant text.
- ``audit-pair``  : Compare a target drawing against a reference drawing (labels + optional ink F1 heatmap).

No proprietary fixtures or local paths are embedded; Pillow is imported lazily only for ink heatmaps.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import subprocess
import sys
from collections import Counter, defaultdict
from typing import Any

TOKEN_RE = re.compile(r"[A-Za-z0-9_.\-/Ø°±]+|[\u4e00-\u9fff]+")


def pct(vals: list[float], p: float) -> float:
    if not vals:
        return 0.0
    ordered = sorted(vals)
    idx = min(len(ordered) - 1, max(0, int(round((len(ordered) - 1) * p))))
    return ordered[idx]


def norm_txt(raw: str | None) -> str:
    s = (raw or "").strip()
    s = re.sub(r"\s+", "", s)
    return (
        s.replace("%%C", "Ø")
        .replace("%%c", "Ø")
        .replace("%%D", "°")
        .replace("%%d", "°")
        .replace("%%P", "±")
        .replace("%%p", "±")
    )


def tokenize_txt(raw: str | None) -> list[str]:
    norm = (raw or "").strip()
    norm = (
        norm.replace("%%C", "Ø")
        .replace("%%c", "Ø")
        .replace("%%D", "°")
        .replace("%%d", "°")
        .replace("%%P", "±")
        .replace("%%p", "±")
    )
    return [tok for tok in TOKEN_RE.findall(norm) if tok]


def box_area(pb: list[float]) -> float:
    return max(0.0, pb[2] - pb[0]) * max(0.0, pb[3] - pb[1])


def box_inter(a: list[float], b: list[float]) -> float:
    ix0, iy0 = max(a[0], b[0]), max(a[1], b[1])
    ix1, iy1 = min(a[2], b[2]), min(a[3], b[3])
    if ix1 <= ix0 or iy1 <= iy0:
        return 0.0
    return (ix1 - ix0) * (iy1 - iy0)


def detect_collisions(
    labels: list[dict[str, Any]],
    min_overlap_ratio: float = 0.35,
) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """Sweep-line O(N log N) label-vs-label collision and duplicate-draw detector."""
    items: list[tuple[float, float, list[float], float, dict[str, Any]]] = []
    for label in labels:
        pb = label.get("pixel_bbox")
        if not pb or len(pb) != 4:
            continue
        area = box_area(pb)
        if area < 4.0:
            continue
        items.append((pb[0], pb[2], pb, area, label))
    items.sort(key=lambda x: x[0])

    active: list[tuple[float, float, list[float], float, dict[str, Any]]] = []
    collisions: list[dict[str, Any]] = []
    dups: list[dict[str, Any]] = []
    for x0, x1, pb, area, label in items:
        active = [entry for entry in active if entry[1] > x0]
        l_norm = norm_txt(label.get("text"))
        for _ax0, _ax1, apb, aarea, other in active:
            inter = box_inter(pb, apb)
            if inter <= 0.0:
                continue
            ratio = inter / max(min(area, aarea), 1e-6)
            if ratio < min_overlap_ratio:
                continue
            same = bool(l_norm) and l_norm == norm_txt(other.get("text"))
            rec = {
                "ratio": round(ratio, 3),
                "same_text": same,
                "a_handle": other.get("handle"),
                "b_handle": label.get("handle"),
                "a_text": (other.get("text") or "")[:24],
                "b_text": (label.get("text") or "")[:24],
                "px": [round(v, 1) for v in pb],
            }
            if same and ratio >= 0.7:
                dups.append(rec)
            else:
                collisions.append(rec)
        active.append((x0, x1, pb, area, label))
    return dups, collisions


def detect_alignment_drift(
    orig_labels: list[dict[str, Any]],
    ref_labels: list[dict[str, Any]],
    min_shift_px: float = 12.0,
) -> list[dict[str, Any]]:
    """Flag unique identical labels shifted horizontally (e.g. left vs center anchor)."""
    by_ref: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for item in ref_labels:
        nt = norm_txt(item.get("text"))
        if len(nt) >= 4:
            by_ref[nt].append(item)
    suspects: list[dict[str, Any]] = []
    for item in orig_labels:
        nt = norm_txt(item.get("text"))
        if not nt or len(by_ref.get(nt, ())) != 1:
            continue
        ob = item.get("pixel_bbox")
        rb = by_ref[nt][0].get("pixel_bbox")
        if not ob or not rb or len(ob) != 4 or len(rb) != 4:
            continue
        w_o = ob[2] - ob[0]
        w_r = rb[2] - rb[0]
        dx_left = ob[0] - rb[0]
        dy_top = ob[1] - rb[1]
        if abs(dx_left) > min_shift_px and abs(dy_top) < 10.0 and w_o > 30.0:
            ratio = abs(dx_left) / max(1.0, w_r)
            if 0.35 <= ratio <= 0.65:
                kind = "CENTER_VS_LEFT"
            elif 0.8 <= ratio <= 1.2:
                kind = "RIGHT_VS_LEFT"
            else:
                kind = "OTHER_SHIFT"
            suspects.append(
                {
                    "kind": kind,
                    "dx_px": round(dx_left, 1),
                    "w_orig": round(w_o, 1),
                    "w_ref": round(w_r, 1),
                    "handle": item.get("handle"),
                    "text": nt[:24],
                }
            )
    suspects.sort(key=lambda s: -abs(s["dx_px"]))
    return suspects


def match_labels(
    orig_labels: list[dict[str, Any]],
    ref_labels: list[dict[str, Any]],
) -> dict[str, Any]:
    """Compare normalized exact labels and delimiter-tokenized recall against a reference."""
    o_by_txt: dict[str, list[dict[str, Any]]] = defaultdict(list)
    r_by_txt: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for label in orig_labels:
        nt = norm_txt(label.get("text"))
        if nt:
            o_by_txt[nt].append(label)
    for label in ref_labels:
        nt = norm_txt(label.get("text"))
        if nt:
            r_by_txt[nt].append(label)

    def center(item: dict[str, Any]) -> tuple[float, float]:
        pb = item.get("pixel_bbox") or [0.0, 0.0, 0.0, 0.0]
        return (0.5 * (pb[0] + pb[2]), 0.5 * (pb[1] + pb[3]))

    matched = 0
    drifts_px: list[float] = []
    missing: Counter[str] = Counter()
    phantom: Counter[str] = Counter()
    for key in set(o_by_txt) | set(r_by_txt):
        ol = list(o_by_txt.get(key, ()))
        rl = list(r_by_txt.get(key, ()))
        used = [False] * len(ol)
        for r_item in rl:
            rx, ry = center(r_item)
            best_j, best_d = -1, float("inf")
            for j, o_item in enumerate(ol):
                if used[j]:
                    continue
                ox, oy = center(o_item)
                dist = math.hypot(ox - rx, oy - ry)
                if dist < best_d:
                    best_d, best_j = dist, j
            if best_j >= 0:
                used[best_j] = True
                matched += 1
                drifts_px.append(best_d)
            else:
                missing[key] += 1
        for j, _o_item in enumerate(ol):
            if not used[j]:
                phantom[key] += 1

    o_toks: Counter[str] = Counter()
    r_toks: Counter[str] = Counter()
    for label in orig_labels:
        o_toks.update(tokenize_txt(label.get("text")))
    for label in ref_labels:
        r_toks.update(tokenize_txt(label.get("text")))
    tok_matched = sum((o_toks & r_toks).values())
    tok_ref_total = sum(r_toks.values())
    tok_orig_total = sum(o_toks.values())

    r_tot = sum(len(v) for v in r_by_txt.values())
    o_tot = sum(len(v) for v in o_by_txt.values())
    return {
        "matched": matched,
        "orig_texts": o_tot,
        "ref_texts": r_tot,
        "recall": round(matched / max(1, r_tot), 4),
        "precision": round(matched / max(1, o_tot), 4),
        "token_recall": round(tok_matched / max(1, tok_ref_total), 4),
        "token_precision": round(tok_matched / max(1, tok_orig_total), 4),
        "drift_px_p50": round(pct(drifts_px, 0.50), 2) if drifts_px else 0.0,
        "drift_px_p95": round(pct(drifts_px, 0.95), 2) if drifts_px else 0.0,
        "drift_px_max": round(max(drifts_px), 2) if drifts_px else 0.0,
        "missing_top": missing.most_common(12),
        "phantom_top": phantom.most_common(12),
    }


def _edge_clips(labels: list[dict[str, Any]], width: int) -> list[dict[str, Any]]:
    return [
        label
        for label in labels
        if (pb := label.get("pixel_bbox"))
        and len(pb) == 4
        and pb[2] >= width - 0.5
        and (pb[2] - pb[0]) > 40.0
    ]


def audit_labels_data(
    orig_data: dict[str, Any],
    ref_data: dict[str, Any] | None = None,
) -> dict[str, Any]:
    """Run all layout, overflow, collision, duplicate, and optional differential checks."""
    issues: list[dict[str, Any]] = []
    ow = int(orig_data.get("image_width", 0))
    oh = int(orig_data.get("image_height", 0))
    o_labels = orig_data.get("labels", [])
    r_labels = ref_data.get("labels", []) if ref_data else None

    if ref_data is not None:
        rw = int(ref_data.get("image_width", 0))
        rh = int(ref_data.get("image_height", 0))
        o_ar, r_ar = ow / max(1, oh), rw / max(1, rh)
        if abs(o_ar - r_ar) / max(r_ar, 1e-6) > 0.05:
            issues.append(
                {
                    "code": "ASPECT_DRIFT",
                    "detail": f"orig={ow}x{oh} ({o_ar:.3f}) vs ref={rw}x{rh} ({r_ar:.3f})",
                }
            )

    hs = [
        float(l["height_px"])
        for l in (r_labels if r_labels else o_labels)
        if float(l.get("height_px", 0.0)) > 0.0
    ]
    h_p99 = pct(hs, 0.99) if hs else 0.0
    if h_p99 > 0.0:
        for label in o_labels:
            hp = float(label.get("height_px", 0.0))
            if hp > max(40.0, h_p99 * 3.0):
                issues.append(
                    {
                        "code": "GIANT_TEXT",
                        "handle": label.get("handle"),
                        "detail": f"h={hp:.1f}px (p99={h_p99:.1f}px) text={str(label.get('text',''))[:24]!r}",
                    }
                )

    o_clips = _edge_clips(o_labels, ow)
    r_clips = _edge_clips(r_labels, int(ref_data.get("image_width", 0))) if ref_data else []
    if len(o_clips) > len(r_clips):
        for label in o_clips[:8]:
            issues.append(
                {
                    "code": "RIGHT_EDGE_OVERFLOW",
                    "handle": label.get("handle"),
                    "detail": f"px={label.get('pixel_bbox')} text={str(label.get('text',''))[:32]!r}",
                }
            )

    o_ws = [
        (l["pixel_bbox"][2] - l["pixel_bbox"][0], l)
        for l in o_labels
        if l.get("pixel_bbox") and len(l["pixel_bbox"]) == 4
    ]
    ref_ws = [
        l["pixel_bbox"][2] - l["pixel_bbox"][0]
        for l in (r_labels if r_labels else o_labels)
        if l.get("pixel_bbox") and len(l["pixel_bbox"]) == 4
    ]
    w_p99 = pct(ref_ws, 0.99) if ref_ws else 0.0
    if w_p99 > 0.0:
        wide = sorted(
            (
                (w, l)
                for w, l in o_ws
                if w > max(200.0, w_p99 * 1.8) and "\n" not in str(l.get("text", ""))
            ),
            key=lambda x: -x[0],
        )
        for w, label in wide[:6]:
            issues.append(
                {
                    "code": "WIDE_UNWRAPPED_LINE",
                    "handle": label.get("handle"),
                    "detail": f"w={w:.1f}px (p99={w_p99:.1f}px) text={str(label.get('text',''))[:32]!r}",
                }
            )

    o_dups, o_cols = detect_collisions(o_labels)
    r_dups, r_cols = detect_collisions(r_labels) if r_labels is not None else ([], [])
    if len(o_dups) > len(r_dups):
        issues.append(
            {
                "code": "DUPLICATE_LABELS",
                "detail": f"orig={len(o_dups)} vs ref={len(r_dups)}",
                "sample": o_dups[:3],
            }
        )
    col_limit = max(len(r_cols) + 5, int(len(r_cols) * 1.5)) if r_labels is not None else 25
    if len(o_cols) > col_limit:
        issues.append(
            {
                "code": "EXCESS_COLLISIONS",
                "detail": f"orig={len(o_cols)} vs ref={len(r_cols)}",
                "sample": o_cols[:3],
            }
        )

    result: dict[str, Any] = {
        "orig_label_count": len(o_labels),
        "collisions": {
            "orig_dups": len(o_dups),
            "ref_dups": len(r_dups),
            "orig_cols": len(o_cols),
            "ref_cols": len(r_cols),
        },
        "issues": issues,
        "issue_count": len(issues),
    }
    if r_labels is not None:
        result["text_diff"] = match_labels(o_labels, r_labels)
        align_suspects = detect_alignment_drift(o_labels, r_labels)
        result["alignment_suspects"] = align_suspects[:12]
        for s in align_suspects[:6]:
            if s["kind"] in ("CENTER_VS_LEFT", "RIGHT_VS_LEFT"):
                issues.append(
                    {
                        "code": "ALIGNMENT_DRIFT",
                        "handle": s["handle"],
                        "detail": f"{s['kind']} dx={s['dx_px']:+.1f}px text={s['text']!r}",
                    }
                )
        result["issue_count"] = len(issues)
    return result


def make_ink_heatmap(
    orig_png: str,
    ref_png: str,
    out_jpg: str,
    ink_thresh: int = 240,
    max_edge: int = 1000,
    max_bytes: int = 96000,
) -> dict[str, Any] | None:
    """Compute foreground ink F1 and save a compressed Red/Blue/Dark diff JPEG (requires Pillow)."""
    try:
        from PIL import Image, ImageDraw
    except ImportError:
        return None
    im_o = Image.open(orig_png).convert("L")
    im_r = Image.open(ref_png).convert("L")
    if im_o.size != im_r.size:
        return None
    w, h = im_o.size
    bo, br = im_o.tobytes(), im_r.tobytes()
    both = o_only = r_only = 0
    rgb = bytearray(w * h * 3)
    for i in range(w * h):
        io, ir = bo[i] < ink_thresh, br[i] < ink_thresh
        j = i * 3
        if io and ir:
            both += 1
            rgb[j] = 45
            rgb[j + 1] = 45
            rgb[j + 2] = 45
        elif ir:
            r_only += 1
            rgb[j] = 225
            rgb[j + 1] = 45
            rgb[j + 2] = 45
        elif io:
            o_only += 1
            rgb[j] = 35
            rgb[j + 1] = 110
            rgb[j + 2] = 235
        else:
            rgb[j] = 255
            rgb[j + 1] = 255
            rgb[j + 2] = 255
    prec = both / max(1, both + o_only)
    rec = both / max(1, both + r_only)
    f1 = 2.0 * prec * rec / max(1e-9, prec + rec)
    diff_im = Image.frombytes("RGB", (w, h), bytes(rgb))
    if max(diff_im.size) > max_edge:
        diff_im.thumbnail((max_edge, max_edge), Image.Resampling.LANCZOS)
    ImageDraw.Draw(diff_im).text(
        (6, 4),
        f"INK F1={f1:.3f} (red=ref_only blue=orig_only dark=match)",
        fill=(0, 0, 0),
    )
    quality = 82
    diff_im.save(out_jpg, "JPEG", quality=quality, optimize=True)
    while os.path.getsize(out_jpg) > max_bytes and quality > 40:
        quality -= 8
        diff_im.save(out_jpg, "JPEG", quality=quality, optimize=True)
    while os.path.getsize(out_jpg) > max_bytes and max(diff_im.size) > 480:
        diff_im.thumbnail(
            (int(diff_im.width * 0.85), int(diff_im.height * 0.85)),
            Image.Resampling.LANCZOS,
        )
        diff_im.save(out_jpg, "JPEG", quality=quality, optimize=True)
    return {
        "ink_precision": round(prec, 4),
        "ink_recall": round(rec, 4),
        "ink_f1": round(f1, 4),
        "heatmap_jpg": out_jpg,
        "heatmap_kb": os.path.getsize(out_jpg) // 1024,
    }


def _render_labels(
    bin_path: str,
    drawing: str,
    out_png: str,
    out_lbl: str,
    bbox: str | None,
) -> dict[str, Any]:
    cmd = [bin_path, "render", drawing, "-o", out_png, "--labels-json", out_lbl]
    if bbox:
        cmd += ["--bbox", bbox]
    subprocess.run(cmd, check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    with open(out_lbl, encoding="utf-8") as fh:
        return json.load(fh)


def _print_summary(report: dict[str, Any], tag: str) -> None:
    print(f"=== VISUAL AUDIT [{tag}] issues={report['issue_count']} ===")
    if "text_diff" in report:
        td = report["text_diff"]
        print(
            f"  TEXT: recall={td['recall']:.3f} tok_rec={td['token_recall']:.3f} "
            f"prec={td['precision']:.3f} p50={td['drift_px_p50']:.2f}px"
        )
    col = report["collisions"]
    print(
        f"  COLS: dups={col['orig_dups']}(ref={col['ref_dups']}) "
        f"cols={col['orig_cols']}(ref={col['ref_cols']})"
    )
    if report.get("ink_diff"):
        ink = report["ink_diff"]
        print(
            f"  INK : F1={ink['ink_f1']:.3f} prec={ink['ink_precision']:.3f} "
            f"rec={ink['ink_recall']:.3f} ({ink['heatmap_kb']}KB)"
        )
    for iss in report["issues"]:
        print(f"  - {iss['code']}: {iss.get('handle') or '-'} {iss.get('detail', '')}")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_lbl = sub.add_parser("audit-labels", help="Audit label JSON files directly.")
    p_lbl.add_argument("--orig", required=True)
    p_lbl.add_argument("--ref", default=None)
    p_lbl.add_argument("--tag", default="labels")
    p_lbl.add_argument("--json-out", default=None)
    p_lbl.add_argument("--strict", action="store_true")

    p_self = sub.add_parser("self-audit", help="Render and audit a single drawing.")
    p_self.add_argument("--bin", required=True)
    p_self.add_argument("--dwg", required=True)
    p_self.add_argument("--out-dir", required=True)
    p_self.add_argument("--bbox", default=None)
    p_self.add_argument("--tag", default="self")
    p_self.add_argument("--strict", action="store_true")

    p_pair = sub.add_parser("audit-pair", help="Render and compare a drawing against a reference.")
    p_pair.add_argument("--bin", required=True)
    p_pair.add_argument("--orig", required=True)
    p_pair.add_argument("--ref", required=True)
    p_pair.add_argument("--out-dir", required=True)
    p_pair.add_argument("--bbox", default=None)
    p_pair.add_argument("--tag", default="pair")
    p_pair.add_argument("--strict", action="store_true")

    args = parser.parse_args(argv)
    if args.cmd == "audit-labels":
        with open(args.orig, encoding="utf-8") as fh:
            orig_data = json.load(fh)
        ref_data = None
        if args.ref:
            with open(args.ref, encoding="utf-8") as fh:
                ref_data = json.load(fh)
        report = audit_labels_data(orig_data, ref_data)
        if args.json_out:
            with open(args.json_out, "w", encoding="utf-8") as fh:
                json.dump(report, fh, ensure_ascii=False, indent=2)
    elif args.cmd == "self-audit":
        os.makedirs(args.out_dir, exist_ok=True)
        out_png = os.path.join(args.out_dir, f"{args.tag}.png")
        out_lbl = os.path.join(args.out_dir, f"{args.tag}_labels.json")
        orig_data = _render_labels(args.bin, args.dwg, out_png, out_lbl, args.bbox)
        report = audit_labels_data(orig_data, None)
    else:
        os.makedirs(args.out_dir, exist_ok=True)
        orig_png = os.path.join(args.out_dir, f"{args.tag}_orig.png")
        ref_png = os.path.join(args.out_dir, f"{args.tag}_ref.png")
        orig_lbl = os.path.join(args.out_dir, f"{args.tag}_orig_labels.json")
        ref_lbl = os.path.join(args.out_dir, f"{args.tag}_ref_labels.json")
        orig_data = _render_labels(args.bin, args.orig, orig_png, orig_lbl, args.bbox)
        ref_data = _render_labels(args.bin, args.ref, ref_png, ref_lbl, args.bbox)
        report = audit_labels_data(orig_data, ref_data)
        report["ink_diff"] = make_ink_heatmap(
            orig_png, ref_png, os.path.join(args.out_dir, f"{args.tag}_ink_diff.jpg")
        )
        with open(os.path.join(args.out_dir, f"{args.tag}_audit.json"), "w", encoding="utf-8") as fh:
            json.dump(report, fh, ensure_ascii=False, indent=2)

    _print_summary(report, args.tag)
    if args.strict and report["issue_count"] > 0:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
