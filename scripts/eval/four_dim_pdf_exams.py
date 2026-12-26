#!/usr/bin/env python3
"""Synthetic torture exams for the 5 industry PDF<->DWG traps and multi-scale takeoff isolation.

Zero private data. Uses standard PDF 1.7 streams (via pikepdf) and ezdxf to test:
  1. AutoCAD PDFSHX=2 (`3 Tr` invisible searchable text + stroked glyph geometry) -> no duplicate ghost text.
  2. 4-segment cubic Bezier circle -> reconstructed as native CIRCLE (compact NoP, snappable center/radius).
  3. Collinear dashed strokes + adjacent table short lines -> total stroke length conserved without swallowing table lines.
  4. NTS fail-closed scale guard (`$INSUNITS=0`, zero physical-area hallucination) + multi-scale Model frame isolation.
  5. Nested `q ... W n ... Q` clip stack containment + pure raster scanned blueprint deterministic handoff/block.
"""
from __future__ import annotations

import json
import math
import subprocess
from pathlib import Path
from typing import Any

import ezdxf

try:
    import pikepdf as _pikepdf
except ImportError:
    _pikepdf = None

PT_PER_MM = 72.0 / 25.4
BEZIER_KAPPA = 0.5522847498307936


def _mm(val_mm: float) -> float:
    return val_mm * PT_PER_MM


def write_vector_pdf(
    dst: Path,
    width_pt: float,
    height_pt: float,
    content_stream: str,
    *,
    with_raster_xobject: bool = False,
) -> Path:
    """Emit a spec-compliant ISO 32000-1 PDF 1.4 with exact byte-offset xref table."""
    stream_bytes = content_stream.encode("ascii")
    objs: list[bytes] = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    ]
    xobj_entry = b" /XObject << /Im0 6 0 R >>" if with_raster_xobject else b""
    page_obj = (
        f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width_pt:.3f} {height_pt:.3f}] "
        f"/Resources << /Font << /F1 5 0 R >>"
    ).encode("ascii") + xobj_entry + b" >> /Contents 4 0 R >>"
    objs.append(page_obj)
    objs.append(
        f"<< /Length {len(stream_bytes)} >>\nstream\n".encode("ascii")
        + stream_bytes
        + b"\nendstream"
    )
    objs.append(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
    if with_raster_xobject:
        raw_pixels = bytes(((r + c) % 2) * 180 + 40 for r in range(8) for c in range(8))
        objs.append(
            f"<< /Type /XObject /Subtype /Image /Width 8 /Height 8 "
            f"/ColorSpace /DeviceGray /BitsPerComponent 8 /Length {len(raw_pixels)} >>\nstream\n".encode("ascii")
            + raw_pixels
            + b"\nendstream"
        )

    buf = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
    offsets = [0]
    for idx, body in enumerate(objs, start=1):
        offsets.append(len(buf))
        buf.extend(f"{idx} 0 obj\n".encode("ascii"))
        buf.extend(body)
        buf.extend(b"\nendobj\n")

    xref_pos = len(buf)
    buf.extend(f"xref\n0 {len(offsets)}\n".encode("ascii"))
    buf.extend(b"0000000000 65535 f \n")
    for off in offsets[1:]:
        buf.extend(f"{off:010d} 00000 n \n".encode("ascii"))
    buf.extend(
        f"trailer\n<< /Size {len(offsets)} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n".encode("ascii")
    )
    dst.write_bytes(bytes(buf))
    if _pikepdf is not None:
        with _pikepdf.open(dst):
            pass
    return dst


def _run_json(bin_path: str, args: list[str], *, timeout: int = 60) -> tuple[int, dict[str, Any]]:
    cp = subprocess.run([bin_path, *args], check=False, capture_output=True, text=True, timeout=timeout)
    payload: dict[str, Any] = {}
    txt = cp.stdout.strip()
    if txt:
        idx = txt.rfind("}")
        payload = json.loads(txt[: idx + 1] if idx != -1 else txt)
    return cp.returncode, payload


def _exam1_pdfshx_tr3_dedup(bin_path: str, work: Path) -> dict[str, Any]:
    """AutoCAD PDFSHX=2: `3 Tr` hidden text + stroked glyph polylines at the exact same coords."""
    x0, y0 = _mm(30.0), _mm(45.0)
    # Visible stroked "glyphs" + outer border + invisible `3 Tr` text overlay
    strokes = [
        f"0 0 0 RG 1 w {_mm(10):.2f} {_mm(10):.2f} {_mm(120):.2f} {_mm(80):.2f} re S",
        f"0.6 w {x0:.2f} {y0:.2f} m {x0 + 6:.2f} {y0 + 10:.2f} l {x0 + 12:.2f} {y0:.2f} l S",
        f"BT 3 Tr /F1 10 Tf {x0:.2f} {y0:.2f} Td (ROOM-208) Tj ET",
        f"BT 3 Tr /F1 9 Tf {_mm(15):.2f} {_mm(15):.2f} Td (SCALE 1:100) Tj ET",
    ]
    write_vector_pdf(work / "exam1_tr3.pdf", _mm(160), _mm(110), "\n".join(strokes))
    js = """
    const imp = cad.importPdf("exam1_tr3.pdf", "exam1_out.dxf", { scale: "auto" });
    const q = cad.query("exam1_out.dxf", { type: "ANY_TEXT", limit: 50 });
    return { imp, texts: q.entities.map(e => e.text) };
    """
    rc, res = _run_json(bin_path, ["eval", "--workspace", str(work), "--json", "--code", js])
    data = res.get("result") or {}
    texts = [t for t in (data.get("texts") or []) if t]
    room_hits = [t for t in texts if "ROOM-208" in t]
    ok = rc == 0 and res.get("ok") is True and len(room_hits) == 1
    return {
        "exam": "pdfshx_tr3_no_duplicate_text",
        "ok": ok,
        "room_208_text_count": len(room_hits),
        "texts_extracted": texts,
    }


def _exam2_bezier_true_circle(bin_path: str, work: Path) -> dict[str, Any]:
    """4-segment cubic Bezier circle -> native CIRCLE entity with compact primitive count."""
    cx, cy, r = 150.0, 120.0, 50.0
    k = r * BEZIER_KAPPA
    stream = "\n".join(
        [
            "0 0 0 RG 1 w",
            f"{cx + r:.4f} {cy:.4f} m",
            f"{cx + r:.4f} {cy + k:.4f} {cx + k:.4f} {cy + r:.4f} {cx:.4f} {cy + r:.4f} c",
            f"{cx - k:.4f} {cy + r:.4f} {cx - r:.4f} {cy + k:.4f} {cx - r:.4f} {cy:.4f} c",
            f"{cx - r:.4f} {cy - k:.4f} {cx - k:.4f} {cy - r:.4f} {cx:.4f} {cy - r:.4f} c",
            f"{cx + k:.4f} {cy - r:.4f} {cx + r:.4f} {cy - k:.4f} {cx + r:.4f} {cy:.4f} c",
            "S",
        ]
    )
    write_vector_pdf(work / "exam2_circle.pdf", 300.0, 240.0, stream)
    js = """
    const imp = cad.importPdf("exam2_circle.pdf", "exam2_circle.dwg", { scale: "paper", curveMode: "native" });
    const allEnts = cad.query("exam2_circle.dwg", { limit: 200 });
    const circles = cad.query("exam2_circle.dwg", { type: "CIRCLE", limit: 20 });
    return { total: allEnts.total, circles: circles.entities };
    """
    rc, res = _run_json(bin_path, ["eval", "--workspace", str(work), "--json", "--code", js])
    data = res.get("result") or {}
    circles = data.get("circles") or []
    total_nop = int(data.get("total") or 0)
    radius_ok = False
    if circles:
        bb = circles[0].get("bbox") or [0, 0, 0, 0]
        diam_mm = (bb[2] - bb[0])
        expected_diam_mm = (2.0 * r) / PT_PER_MM
        radius_ok = abs(diam_mm - expected_diam_mm) / expected_diam_mm < 0.01
    ok = rc == 0 and len(circles) == 1 and total_nop <= 4 and radius_ok
    return {
        "exam": "bezier_circle_native_compactness",
        "ok": ok,
        "circles_reconstructed": len(circles),
        "total_primitives_nop": total_nop,
        "radius_within_1pct": radius_ok,
    }


def _exam3_dashed_and_table_lines(bin_path: str, work: Path) -> dict[str, Any]:
    """20 collinear dash segments + 3 independent table short lines -> length conserved, table lines preserved."""
    cmds = ["0 0 0 RG 0.8 w"]
    # 20 collinear 4mm dashes separated by 2mm gaps along y=60mm -> 80mm ink length
    for i in range(20):
        x = 20.0 + i * 6.0
        cmds.append(f"{_mm(x):.3f} {_mm(60):.3f} m {_mm(x + 4.0):.3f} {_mm(60):.3f} l S")
    # 3 distinct parallel short table lines of 15mm each at y=20, 26, 32mm -> 45mm ink length
    for y in (20.0, 26.0, 32.0):
        cmds.append(f"{_mm(20):.3f} {_mm(y):.3f} m {_mm(35):.3f} {_mm(y):.3f} l S")
    write_vector_pdf(work / "exam3_dashes.pdf", _mm(180), _mm(100), "\n".join(cmds))
    js = """
    cad.importPdf("exam3_dashes.pdf", "exam3_dashes.dxf", { scale: "paper" });
    const m = cad.measure("exam3_dashes.dxf", { layout: "Model" });
    const tableBand = cad.query("exam3_dashes.dxf", { bbox: [15, 15, 40, 36], limit: 50 });
    return { linearLen: m.total_linear_length, tableEntities: tableBand.total };
    """
    rc, res = _run_json(bin_path, ["eval", "--workspace", str(work), "--json", "--code", js])
    data = res.get("result") or {}
    got_len = float(data.get("linearLen") or 0.0)
    table_ents = int(data.get("tableEntities") or 0)
    # In paper mm: 20*4 + 3*15 = 125mm (or if dash-merged into continuous polyline: 118 + 45 = 163mm)
    len_ok = (122.0 <= got_len <= 166.0)
    ok = rc == 0 and table_ents >= 3 and len_ok
    return {
        "exam": "collinear_dashes_and_table_preservation",
        "ok": ok,
        "measured_length_mm": round(got_len, 3),
        "table_short_lines_preserved": table_ents,
    }


def _exam4_nts_and_multiscale_isolation(bin_path: str, work: Path) -> dict[str, Any]:
    """NTS PDF must fail-closed ($INSUNITS=0); multi-scale Model sheet must isolate local bbox & split frames."""
    nts_stream = (
        f"0 0 0 RG 1 w {_mm(20):.2f} {_mm(20):.2f} {_mm(50):.2f} {_mm(40):.2f} re S\n"
        f"BT /F1 10 Tf {_mm(20):.2f} {_mm(10):.2f} Td (SCALE: NTS) Tj ET\n"
    )
    nts_pdf = write_vector_pdf(work / "exam4a_nts.pdf", _mm(120), _mm(90), nts_stream)
    rc_i, ins_payload = _run_json(bin_path, ["inspect", str(nts_pdf), "--json"])
    ins = ins_payload.get("inspect") or ins_payload
    probe = ins.get("probe") or {}
    nts_ok = rc_i == 0 and probe.get("pdf_scale_ratio") is None

    # Build multi-scale Model DXF: giant enclosing outer border + Frame A (5m x 4m = 20m2 room) + Frame B (enlarged node)
    dxf_path = work / "exam4b_multiscale.dxf"
    doc = ezdxf.new("R2013")
    doc.header["$INSUNITS"] = 4  # mm
    msp = doc.modelspace()
    # Giant outer sheet wrapper [-2000, -2000]..[60000, 30000] (1,984 m2 if accidentally leaked!)
    msp.add_lwpolyline([(-2000, -2000), (60000, -2000), (60000, 30000), (-2000, 30000)], close=True, dxfattribs={"layer": "BORDER"})
    # Sub-frame 1 at [0..12000, 0..9000] containing a 5000x4000 (20.0 m2) room + witness dimension
    msp.add_lwpolyline([(0, 0), (12000, 0), (12000, 9000), (0, 9000)], close=True, dxfattribs={"layer": "FRAME"})
    msp.add_lwpolyline([(1000, 1000), (6000, 1000), (6000, 5000), (1000, 5000)], close=True, dxfattribs={"layer": "A-WALL"})
    dim1 = msp.add_linear_dim(base=(3500, 700), p1=(1000, 1000), p2=(6000, 1000), angle=0)
    dim1.render()
    # Sub-frame 2 at [25000..37000, 0..9000] representing an enlarged 1:20 detail drawn 5x larger in CAD units
    msp.add_lwpolyline([(25000, 0), (37000, 0), (37000, 9000), (25000, 9000)], close=True, dxfattribs={"layer": "FRAME"})
    msp.add_lwpolyline([(26000, 1000), (36000, 1000), (36000, 8000), (26000, 8000)], close=True, dxfattribs={"layer": "DETAIL"})
    doc.saveas(dxf_path)

    # Local bbox query around Room 1 [500,500,6500,5500] MUST return 20.0 m2 (2e7 mm2) and NEVER leak outer borders!
    rc_m, m_payload = _run_json(
        bin_path,
        ["measure", str(dxf_path), "--loops", "--bbox", "500,500,6500,5500", "--layout", "Model", "--json"],
    )
    loops = m_payload.get("loops") or []
    areas_m2 = [
        float(lp["area_m2"]) if lp.get("area_m2") is not None else float(lp.get("area") or 0.0) * 1e-6
        for lp in loops
    ]
    isolation_ok = rc_m == 0 and len(areas_m2) == 1 and math.isclose(areas_m2[0], 20.0, rel_tol=1e-3)

    return {
        "exam": "nts_fail_closed_and_multiscale_bbox_containment",
        "ok": nts_ok and isolation_ok,
        "nts_uncalibrated": nts_ok,
        "local_room_loops_m2": areas_m2,
    }


def _exam5_nested_clip_and_raster_block(bin_path: str, work: Path) -> dict[str, Any]:
    """Nested `q W n ... Q` clip stack must trim out-of-viewport lines; pure raster scan must block vectorization."""
    # Nested clip: outer [20..180, 20..140]pt, inner [40..120, 30..90]pt, diagonal line [0,0]->[240,180]pt
    clip_stream = "q\n20 20 160 120 re W n\nq\n40 30 80 60 re W n\n0 0 0 RG 1 w 0 0 m 240 180 l S\nQ\nQ"
    write_vector_pdf(work / "exam5a_clip.pdf", 250.0, 200.0, clip_stream)
    # Pure raster scan: single /Im0 covering page, zero vector strokes
    write_vector_pdf(
        work / "exam5b_scan.pdf",
        200.0,
        200.0,
        "q 180 0 0 180 10 10 cm /Im0 Do Q\n",
        with_raster_xobject=True,
    )

    rc_ins, scan_ins = _run_json(bin_path, ["inspect", str(work / "exam5b_scan.pdf"), "--json"])
    probe = ((scan_ins.get("inspect") or scan_ins).get("probe")) or {}
    is_raster = bool(probe.get("pdf_is_raster_only"))

    js = """
    const clipRes = cad.importPdf("exam5a_clip.pdf", "exam5a_clip.dxf", { scale: "paper" });
    const clipIns = cad.inspect("exam5a_clip.dxf");
    let scanBlocked = false;
    try {
      cad.importPdf("exam5b_scan.pdf", "should_not_exist.dxf");
    } catch (err) {
      scanBlocked = true;
    }
    return { clipBbox: (clipIns.inspect || clipIns).bbox, scanBlocked };
    """
    rc_e, res = _run_json(bin_path, ["eval", "--workspace", str(work), "--json", "--code", js])
    data = res.get("result") or {}
    raw_bb = data.get("clipBbox")
    if isinstance(raw_bb, dict):
        bb = [
            float(raw_bb.get("xmin", raw_bb.get("min_x", 0.0))),
            float(raw_bb.get("ymin", raw_bb.get("min_y", 0.0))),
            float(raw_bb.get("xmax", raw_bb.get("max_x", 999.0))),
            float(raw_bb.get("ymax", raw_bb.get("max_y", 999.0))),
        ]
    elif isinstance(raw_bb, list) and len(raw_bb) >= 4:
        bb = [float(v) for v in raw_bb[:4]]
    else:
        bb = [0.0, 0.0, 999.0, 999.0]
    # Inner clip max is 120pt = 42.33mm, outer unclipped line would be 240pt = 84.67mm
    max_x_mm = 120.0 / PT_PER_MM + 1.5
    min_x_mm = 40.0 / PT_PER_MM - 1.5
    clip_ok = rc_e == 0 and bb[0] >= min_x_mm and bb[2] <= max_x_mm
    scan_ok = rc_ins == 0 and is_raster and bool(data.get("scanBlocked")) and not (work / "should_not_exist.dxf").exists()

    return {
        "exam": "nested_clip_containment_and_raster_scan_block",
        "ok": clip_ok and scan_ok,
        "clipped_bbox_mm": [round(float(v), 2) for v in bb],
        "raster_only_detected": is_raster,
        "raster_import_blocked": bool(data.get("scanBlocked")),
    }


def run_all_pdf_exams(bin_path: str, work_dir: Path) -> dict[str, Any]:
    work_dir.mkdir(parents=True, exist_ok=True)
    exams = [
        _exam1_pdfshx_tr3_dedup(bin_path, work_dir),
        _exam2_bezier_true_circle(bin_path, work_dir),
        _exam3_dashed_and_table_lines(bin_path, work_dir),
        _exam4_nts_and_multiscale_isolation(bin_path, work_dir),
        _exam5_nested_clip_and_raster_block(bin_path, work_dir),
    ]
    passed = sum(1 for e in exams if e["ok"])
    return {
        "ok": passed == len(exams),
        "passed": passed,
        "total": len(exams),
        "exams": exams,
    }
