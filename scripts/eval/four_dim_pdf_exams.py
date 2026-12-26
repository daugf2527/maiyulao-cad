#!/usr/bin/env python3
"""PR-1..PR-8 Historical PDF<->DWG Regression Exams (8 Concrete Traps from #389..#431).

Zero private data. Emits spec-compliant ISO 32000-1 PDF 1.4 byte-offset xref streams:
  1. `pr5_tr2_faux_bold_and_tr3_dedup_397`: AutoCAD `2 Tr` faux-bold + `3 Tr` hidden text -> zero duplicate ghost text.
  2. `pr2_bezier_circle_and_holed_hatch_390`: 4-seg cubic Bezier -> native `CIRCLE` (`NoP==1`) + Even-Odd holed solid fill.
  3. `pr8_fill_stroke_dedup_and_zero_len_cap_421`: `re B` fill+stroke area non-doubling + `1 J` zero-length round-cap dot preserved.
  4. `pr3_recover_collinear_dashes_vs_table_391`: `mode:"recover"` merges collinear dashes while preserving adjacent table lines.
  5. `pr1_pr4_hybrid_scan_stamp_handoff_389_392`: Full-page raster scan + <500 vector stamp/border -> blocks silent partial DWG by default, succeeds with `allowPartialHybrid: true`.
  6. `pr6_graphic_scale_bar_and_nts_guard_413`: Pure graphic scale bar `0..5..10 METRES` -> `1:200`, `NTS` -> `$INSUNITS=0` uncalibrated.
  7. `pr1_pr7_nested_clip_and_sidecar_images_389_417`: Nested `q W n ... Q` clip containment + `images:"sidecar"` vs `"skip"`.
  8. `dwg_pdf_dwg_physical_aspect_and_layer_roundtrip`: Real multi-layer metric plan `DWG -> PDF -> DWG` preserving OCG layers, circles, texts, and aspect ratio.
"""
from __future__ import annotations

import json
import math
import subprocess
from pathlib import Path
from typing import Any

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
    objs.append(f"<< /Length {len(stream_bytes)} >>\nstream\n".encode("ascii") + stream_bytes + b"\nendstream")
    objs.append(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
    if with_raster_xobject:
        raw_pixels = bytes(((r + c) % 2) * 180 + 40 for r in range(16) for c in range(16))
        objs.append(
            f"<< /Type /XObject /Subtype /Image /Width 16 /Height 16 "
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
    buf.extend(f"trailer\n<< /Size {len(offsets)} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n".encode("ascii"))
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


def _exam1_tr2_faux_bold_and_tr3_dedup(bin_path: str, work: Path) -> dict[str, Any]:
    """PR-5 (#397): `2 Tr` faux-bold fill+stroke text AND `3 Tr` hidden text overlay -> 0 duplicate ghosts."""
    x0, y0 = _mm(30.0), _mm(45.0)
    strokes = [
        f"0 0 0 RG 0 0 0 rg 1 w {_mm(10):.2f} {_mm(10):.2f} {_mm(130):.2f} {_mm(85):.2f} re S",
        f"0.6 w {x0:.2f} {y0:.2f} m {x0 + 6:.2f} {y0 + 10:.2f} l {x0 + 12:.2f} {y0:.2f} l S",
        f"BT 3 Tr /F1 10 Tf {x0:.2f} {y0:.2f} Td (ROOM-208) Tj ET",
        f"BT 2 Tr 0.4 w /F1 11 Tf {_mm(30):.2f} {_mm(70):.2f} Td (BEAM-KL1) Tj ET",
        f"BT 0 Tr /F1 9 Tf {_mm(15):.2f} {_mm(15):.2f} Td (SCALE 1:100) Tj ET",
    ]
    write_vector_pdf(work / "e1.pdf", _mm(160), _mm(110), "\n".join(strokes))
    js = """
    cad.importPdf("e1.pdf", "e1.dxf", { scale: "auto" });
    const texts = cad.query("e1.dxf", { type: "ANY_TEXT", limit: 50 }).entities.map(e => e.text);
    return { texts };
    """
    rc, res = _run_json(bin_path, ["eval", "--workspace", str(work), "--json", "--code", js])
    texts = [str(t) for t in ((res.get("result") or {}).get("texts") or []) if t]
    r208 = sum(1 for t in texts if "ROOM-208" in t)
    kl1 = sum(1 for t in texts if "BEAM-KL1" in t)
    ok = rc == 0 and r208 == 1 and kl1 == 1
    return {"id": "pdf::pr5_tr2_faux_bold_and_tr3_dedup_397", "ok": ok, "room208_count": r208, "beam_kl1_count": kl1}


def _exam2_bezier_circle_and_holed_hatch(bin_path: str, work: Path) -> dict[str, Any]:
    """PR-2 (#390): 4-seg cubic Bezier -> native CIRCLE (`NoP==1`) + compound Even-Odd holed fill."""
    cx, cy, r = 150.0, 120.0, 50.0
    k = r * BEZIER_KAPPA
    c_stream = "\n".join(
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
    # 60x40mm outer filled rect minus 20x10mm inner hole via `f*` (even-odd fill): 2400 - 200 = 2200 mm2
    h_stream = (
        f"0.2 0.2 0.2 rg {_mm(20):.3f} {_mm(20):.3f} {_mm(60):.3f} {_mm(40):.3f} re "
        f"{_mm(40):.3f} {_mm(35):.3f} {_mm(20):.3f} {_mm(10):.3f} re f*\n"
    )
    write_vector_pdf(work / "e2_c.pdf", 300.0, 240.0, c_stream)
    write_vector_pdf(work / "e2_h.pdf", _mm(120), _mm(90), h_stream)
    js = """
    cad.importPdf("e2_c.pdf", "e2_c.dwg", { scale: "paper", curveMode: "native" });
    cad.importPdf("e2_h.pdf", "e2_h.dwg", { scale: "paper" });
    return {
      cTotal: cad.query("e2_c.dwg", { limit: 50 }).total,
      circles: cad.query("e2_c.dwg", { type: "CIRCLE" }).total,
      hatchArea: cad.measure("e2_h.dwg", { layout: "Model" }).hatch_area
    };
    """
    rc, res = _run_json(bin_path, ["eval", "--workspace", str(work), "--json", "--code", js])
    d = res.get("result") or {}
    h_area = float(d.get("hatchArea") or 0.0)
    ok = rc == 0 and d.get("circles") == 1 and d.get("cTotal") == 1 and math.isclose(h_area, 2200.0, rel_tol=0.02)
    return {"id": "pdf::pr2_bezier_circle_and_holed_hatch_390", "ok": ok, "circles": d.get("circles"), "nop": d.get("cTotal"), "holed_hatch_mm2": round(h_area, 2)}


def _exam3_fill_stroke_dedup_and_zero_len_cap(bin_path: str, work: Path) -> dict[str, Any]:
    """PR-8 (#421): `re B` fill+stroke must not double closed area; ISO zero-length `1 J` dot must survive."""
    b_stream = f"0 0 0 RG 0.5 0.5 0.5 rg 1 w {_mm(20):.3f} {_mm(20):.3f} {_mm(50):.3f} {_mm(30):.3f} re B\n"
    dot_stream = f"0 0 0 RG 1 J 4 w {_mm(40):.3f} {_mm(40):.3f} m {_mm(40):.3f} {_mm(40):.3f} l S\n"
    write_vector_pdf(work / "e3_b.pdf", _mm(100), _mm(80), b_stream)
    write_vector_pdf(work / "e3_dot.pdf", _mm(80), _mm(80), dot_stream)
    js = """
    cad.importPdf("e3_b.pdf", "e3_b.dwg", { scale: "paper" });
    cad.importPdf("e3_dot.pdf", "e3_dot.dwg", { scale: "paper" });
    return {
      netArea: cad.measure("e3_b.dwg", { layout: "Model" }).total_net_area,
      dotEntities: cad.query("e3_dot.dwg", { limit: 20 }).total
    };
    """
    rc, res = _run_json(bin_path, ["eval", "--workspace", str(work), "--json", "--code", js])
    d = res.get("result") or {}
    net_a = float(d.get("netArea") or 0.0)
    dots = int(d.get("dotEntities") or 0)
    # 50x30mm = 1500 mm2 (if doubled without dedup it would be 3000 mm2)
    ok = rc == 0 and math.isclose(net_a, 1500.0, rel_tol=0.03) and dots >= 1
    return {"id": "pdf::pr8_fill_stroke_dedup_and_zero_len_cap_421", "ok": ok, "net_area_mm2": round(net_a, 2), "zero_len_dot_entities": dots}


def _exam4_recover_dashes_vs_table(bin_path: str, work: Path) -> dict[str, Any]:
    """PR-3 (#391): `mode:"recover"` merges periodic collinear dashes while keeping table lines intact."""
    cmds = ["0 0 0 RG 0.8 w"]
    for i in range(24):
        x = 15.0 + i * 5.0
        cmds.append(f"{_mm(x):.3f} {_mm(60):.3f} m {_mm(x + 3.0):.3f} {_mm(60):.3f} l S")
    for y in (18.0, 24.0, 30.0):
        cmds.append(f"{_mm(15):.3f} {_mm(y):.3f} m {_mm(35):.3f} {_mm(y):.3f} l S")
    write_vector_pdf(work / "e4_dash.pdf", _mm(160), _mm(90), "\n".join(cmds))
    js = """
    cad.importPdf("e4_dash.pdf", "vis.dxf", { scale: "paper", mode: "visual" });
    cad.importPdf("e4_dash.pdf", "rec.dxf", { scale: "paper", mode: "recover" });
    return {
      visTotal: cad.query("vis.dxf", { limit: 100 }).total,
      recTotal: cad.query("rec.dxf", { limit: 100 }).total,
      tableKept: cad.query("rec.dxf", { bbox: [12, 14, 38, 34], limit: 20 }).total
    };
    """
    rc, res = _run_json(bin_path, ["eval", "--workspace", str(work), "--json", "--code", js])
    d = res.get("result") or {}
    vis_t = int(d.get("visTotal") or 0)
    rec_t = int(d.get("recTotal") or 0)
    tbl = int(d.get("tableKept") or 0)
    ok = rc == 0 and tbl == 3 and rec_t < vis_t
    return {"id": "pdf::pr3_recover_collinear_dashes_vs_table_391", "ok": ok, "visual_nop": vis_t, "recover_nop": rec_t, "table_lines": tbl}


def _exam5_hybrid_scan_stamp_handoff(bin_path: str, work: Path) -> dict[str, Any]:
    """PR-1/PR-4 (#389/#392): Full-page raster scan + sparse vector stamp (<500 vectors) MUST block by default."""
    hybrid_stream = "q 190 0 0 190 5 5 cm /Im0 Do Q\n0.8 0 0 RG 1.2 w 140 15 45 30 re S\nBT /F1 9 Tf 145 25 Td (APPROVED STAMP) Tj ET"
    write_vector_pdf(work / "e5_hybrid.pdf", 200.0, 200.0, hybrid_stream, with_raster_xobject=True)
    js = """
    let blockedDefault = false;
    try {
      cad.importPdf("e5_hybrid.pdf", "bad_silent.dwg");
    } catch (e) {
      blockedDefault = true;
    }
    const explicit = cad.importPdf("e5_hybrid.pdf", "optin_vectors.dwg", { allowPartialHybrid: true });
    const qOpt = cad.query("optin_vectors.dwg", { limit: 20 });
    return { blockedDefault, optinOk: explicit.ok, optinTotal: qOpt.total };
    """
    rc, res = _run_json(bin_path, ["eval", "--workspace", str(work), "--json", "--code", js])
    d = res.get("result") or {}
    ok = (
        rc == 0
        and bool(d.get("blockedDefault"))
        and not (work / "bad_silent.dwg").exists()
        and bool(d.get("optinOk"))
        and int(d.get("optinTotal") or 0) >= 2
    )
    return {"id": "pdf::pr1_pr4_hybrid_scan_stamp_handoff_389_392", "ok": ok, **d}


def _exam6_graphic_scale_bar_and_nts(bin_path: str, work: Path) -> dict[str, Any]:
    """PR-6 (#413): Graphic scale bar `0..5..10 METRES` -> 1:200; `SCALE: NTS` -> uncalibrated."""
    bar_stream = (
        f"0 0 0 RG 0.8 w {_mm(20):.2f} {_mm(30):.2f} m {_mm(70):.2f} {_mm(30):.2f} l S\n"
        f"BT /F1 8 Tf {_mm(20):.2f} {_mm(34):.2f} Td (0) Tj ET\n"
        f"BT /F1 8 Tf {_mm(45):.2f} {_mm(34):.2f} Td (5) Tj ET\n"
        f"BT /F1 8 Tf {_mm(70):.2f} {_mm(34):.2f} Td (10) Tj ET\n"
        f"BT /F1 8 Tf {_mm(42):.2f} {_mm(24):.2f} Td (METRES) Tj ET\n"
    )
    nts_stream = (
        f"0 0 0 RG 1 w {_mm(20):.2f} {_mm(20):.2f} {_mm(50):.2f} {_mm(40):.2f} re S\n"
        f"BT /F1 10 Tf {_mm(20):.2f} {_mm(10):.2f} Td (SCALE: NTS) Tj ET\n"
    )
    write_vector_pdf(work / "e6_bar.pdf", _mm(140), _mm(90), bar_stream)
    write_vector_pdf(work / "e6_nts.pdf", _mm(120), _mm(80), nts_stream)
    _, ins_bar = _run_json(bin_path, ["inspect", str(work / "e6_bar.pdf"), "--json"])
    _, ins_nts = _run_json(bin_path, ["inspect", str(work / "e6_nts.pdf"), "--json"])
    p_bar = ((ins_bar.get("inspect") or ins_bar).get("probe")) or {}
    p_nts = ((ins_nts.get("inspect") or ins_nts).get("probe")) or {}
    ok = p_bar.get("pdf_scale_ratio") == 200.0 and p_nts.get("pdf_scale_ratio") is None
    return {"id": "pdf::pr6_graphic_scale_bar_1to200_and_nts_guard", "ok": ok, "bar_ratio": p_bar.get("pdf_scale_ratio"), "nts_ratio": p_nts.get("pdf_scale_ratio")}


def _exam7_nested_clip_and_sidecar_images(bin_path: str, work: Path) -> dict[str, Any]:
    """PR-1/PR-7 (#389/#417): Nested `q W n ... Q` clip stack + `images:"sidecar"` vs `"skip"`."""
    # Small 20x20pt inset logo (<5% coverage, not a full-page scan) + clipped diagonal line
    stream = "q 20 0 0 20 150 140 cm /Im0 Do Q\nq 20 20 120 100 re W n\nq 40 30 80 60 re W n\n0 0 0 RG 1 w 0 0 m 220 170 l S\nQ Q"
    write_vector_pdf(work / "e7_clip_img.pdf", 220.0, 180.0, stream, with_raster_xobject=True)
    sub_side = work / "e7_side"
    sub_skip = work / "e7_skip"
    sub_side.mkdir(exist_ok=True)
    sub_skip.mkdir(exist_ok=True)
    (sub_side / "in.pdf").write_bytes((work / "e7_clip_img.pdf").read_bytes())
    (sub_skip / "in.pdf").write_bytes((work / "e7_clip_img.pdf").read_bytes())

    _, r_side = _run_json(bin_path, ["eval", "--workspace", str(sub_side), "--json", "--code", 'const r = cad.importPdf("in.pdf", "out.dxf", { scale: "paper", images: "sidecar" }); return { r, bb: (cad.inspect("out.dxf").inspect || cad.inspect("out.dxf")).bbox };'])
    _run_json(bin_path, ["eval", "--workspace", str(sub_skip), "--json", "--code", 'return cad.importPdf("in.pdf", "out.dxf", { scale: "paper", images: "skip" });'])

    pngs_side = list(sub_side.rglob("*.png"))
    pngs_skip = list(sub_skip.rglob("*.png"))
    raw_bb = ((r_side.get("result") or {}).get("bb")) or {}
    xmax = float(raw_bb.get("xmax", raw_bb[2] if isinstance(raw_bb, list) else 999.0))
    # Logo sits at x=150..170pt (52.9..60.0mm), clipped line ends at 120pt (42.3mm); unclipped line would hit 220pt (77.6mm)!
    clip_ok = xmax <= (172.0 / PT_PER_MM)
    sidecar_ok = len(pngs_side) >= 1 and len(pngs_skip) == 0
    return {"id": "pdf::pr1_pr7_nested_clip_and_sidecar_images_389_417", "ok": clip_ok and sidecar_ok, "xmax_mm": round(xmax, 2), "sidecar_pngs": len(pngs_side), "skip_pngs": len(pngs_skip)}


def _exam8_metric_plan_roundtrip_fidelity(bin_path: str, work: Path) -> dict[str, Any]:
    """End-to-end multi-layer plan `DWG -> PDF -> DWG`: OCG layers, native CIRCLE, text, and aspect ratio conserved."""
    r_dir = work / "e8_roundtrip"
    r_dir.mkdir(exist_ok=True)
    js = """
    const d = new cad.Drawing({ units: "mm" });
    d.layer("A-WALL", { color: 1 });
    d.layer("A-EQUIP", { color: 3 });
    d.layer("A-NOTE", { color: 2 });
    d.rect(0, 0, 6000, 4000, { layer: "A-WALL" });
    d.circle(3000, 2000, 600, { layer: "A-EQUIP" });
    d.text(1200, 2000, "PUMP-ROOM-01", { height: 220, layer: "A-NOTE" });
    d.save("plan.dwg");
    cad.render("plan.dwg", "plan.pdf");
    cad.importPdf("plan.pdf", "back.dwg", { scale: "paper", curveMode: "native" });
    const q = cad.query("back.dwg", { limit: 50 });
    const bb = (cad.inspect("back.dwg").inspect || cad.inspect("back.dwg")).bbox;
    return {
      total: q.total,
      layers: [...new Set(q.entities.map(e => e.layer))],
      circles: q.entities.filter(e => e.etype === "CIRCLE").length,
      texts: q.entities.filter(e => e.text).map(e => e.text),
      bb
    };
    """
    rc, res = _run_json(bin_path, ["eval", "--workspace", str(r_dir), "--json", "--code", js])
    d = res.get("result") or {}
    layers = set(d.get("layers") or [])
    texts = [str(t) for t in (d.get("texts") or [])]
    bb = d.get("bb") or {}
    w = float(bb.get("xmax", 0.0)) - float(bb.get("xmin", 0.0)) if isinstance(bb, dict) else 0.0
    h = float(bb.get("ymax", 0.0)) - float(bb.get("ymin", 0.0)) if isinstance(bb, dict) else 0.0
    aspect_ok = h > 0 and math.isclose(w / h, 6000.0 / 4000.0, rel_tol=0.02)
    layers_ok = {"A-WALL", "A-EQUIP", "A-NOTE"}.issubset(layers)
    text_ok = sum(1 for t in texts if "PUMP-ROOM-01" in t) == 1
    circle_ok = int(d.get("circles") or 0) == 1 and int(d.get("total") or 0) <= 10
    ok = rc == 0 and aspect_ok and layers_ok and text_ok and circle_ok
    return {
        "id": "pdf::dwg_pdf_dwg_ocg_circle_text_aspect_fidelity",
        "ok": ok,
        "layers_preserved": sorted(layers),
        "aspect_ratio": round(w / max(h, 1e-6), 4),
        "circles": d.get("circles"),
        "nop": d.get("total"),
    }


def run_all_pdf_exams(bin_path: str, work_dir: Path) -> dict[str, Any]:
    work_dir.mkdir(parents=True, exist_ok=True)
    exams = [
        _exam1_tr2_faux_bold_and_tr3_dedup(bin_path, work_dir),
        _exam2_bezier_circle_and_holed_hatch(bin_path, work_dir),
        _exam3_fill_stroke_dedup_and_zero_len_cap(bin_path, work_dir),
        _exam4_recover_dashes_vs_table(bin_path, work_dir),
        _exam5_hybrid_scan_stamp_handoff(bin_path, work_dir),
        _exam6_graphic_scale_bar_and_nts(bin_path, work_dir),
        _exam7_nested_clip_and_sidecar_images(bin_path, work_dir),
        _exam8_metric_plan_roundtrip_fidelity(bin_path, work_dir),
    ]
    passed = sum(1 for e in exams if e["ok"])
    return {
        "ok": passed == len(exams),
        "passed": passed,
        "total": len(exams),
        "exams": exams,
    }
