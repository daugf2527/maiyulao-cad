#!/usr/bin/env python3
"""Targeted geometry probes derived from upstream library traits (eval-only)."""
import json, math, os, subprocess, sys, tempfile
from pathlib import Path
import ezdxf
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from saferun import safe_run

import common
B = common.cad_bin()
OUT = common.PROBES


def cad(*a, timeout=60):
    r = safe_run([B, *a], timeout=timeout, mem_mb=3072)
    return r, (json.loads(r["out"]) if r["rc"] == 0 and r["out"].strip().startswith("{") else None)


def rect(msp, x0, y0, x1, y1, off=(0, 0)):
    ox, oy = off
    msp.add_lwpolyline([(x0 + ox, y0 + oy), (x1 + ox, y0 + oy), (x1 + ox, y1 + oy), (x0 + ox, y1 + oy)], close=True)


def areas_case(name, shapes, expected, off=(0, 0)):
    doc = ezdxf.new("R2010"); doc.header["$INSUNITS"] = 4
    msp = doc.modelspace()
    for s in shapes:
        rect(msp, *s, off=off)
    td = tempfile.mkdtemp(); p = os.path.join(td, f"{name}.dxf"); doc.saveas(p)
    _, me = cad("measure", p, "--json")
    _, lp = cad("measure", p, "--loops", "--no-vertices", "--json")
    _, au = cad("audit", p, "--json")
    got = {"measure_net": (me or {}).get("total_net_area"), "loops_net": (lp or {}).get("total_net_area"),
           "audit_net": (au or {}).get("total_net_area_cad"), "loops_n": len((lp or {}).get("loops") or [])}
    ok = {k: (v is not None and abs(v - expected) <= 1e-6 * max(1, expected)) for k, v in got.items() if k != "loops_n"}
    return {"case": name, "offset": off, "expected_net": expected, **got, "ok": ok}


def pdf_ink(pdf):
    from PIL import Image
    try:
        import pymupdf  # PyMuPDF: zero external binary dependency, works on CI without poppler-utils
        pymupdf.TOOLS.set_aa_level(0)
        with pymupdf.open(pdf) as doc:
            pix = doc[0].get_pixmap(dpi=72, colorspace=pymupdf.csGRAY, alpha=False)
            im = Image.frombytes("L", (pix.width, pix.height), pix.samples)
    except Exception:
        td = tempfile.mkdtemp(); stem = os.path.join(td, "p")
        subprocess.run(["pdftoppm", "-r", "72", "-gray", "-png", "-singlefile", pdf, stem], capture_output=True, timeout=60, check=True)
        im = Image.open(stem + ".png").convert("L")
    w, h = im.size
    dark = sum(1 for v in im.getdata() if v < 128)
    return dark, (w, h), im


def validate_geometry(rows):
    area = [r for r in rows if "expected_net" in r]
    clip = [r for r in rows if r["case"].startswith("pdf_clamp_long_line")]
    dots = [r for r in rows if r["case"] == "pdf_zero_length_and_points"]
    if len(rows) != 27 or len(area) != 21 or len(clip) != 5 or len(dots) != 1:
        raise AssertionError("geometry cases missing or duplicated")
    if len({(r["case"], tuple(r["offset"])) for r in area}) != 21:
        raise AssertionError("duplicate area case")
    if {r["far"] for r in clip} != {150, 1000, 10000, 100000, 10000000}:
        raise AssertionError("incomplete clipping distances")
    for row in area:
        for key in ("measure_net", "loops_net", "audit_net"):
            value = row.get(key)
            if (row.get("ok", {}).get(key) is not True or type(value) not in (int, float)
                    or not math.isclose(value, row["expected_net"], rel_tol=1e-6, abs_tol=1e-6)):
                raise AssertionError(f"area mismatch {row['case']}/{key}")
    for fmt in ("pdf", "jpg"):
        if dots[0].get(fmt + "_rc") != 0 or dots[0].get("dots_visible_in_" + fmt) is not True:
            raise AssertionError(f"missing points in {fmt}")
        for row in clip:
            slope = row.get(fmt + "_slope")
            if row.get(fmt + "_rc") != 0 or type(slope) not in (int, float) or not abs(slope - 0.3) <= 0.01:
                raise AssertionError(f"clip mismatch {row['case']}/{fmt}")


def main():
    rows = []
    sq = (0, 0, 100, 100)
    geo = {
        # even-odd semantics: outer - holes + islands
        "two_sibling_holes": ([sq, (10, 10, 40, 90), (60, 10, 90, 90)], 10000 - 2400 - 2400),
        "island_in_sibling_hole_104": ([sq, (10, 10, 40, 90), (60, 10, 90, 90), (20, 40, 30, 60)], 10000 - 4800 + 200),
        "island_with_hole": ([sq, (10, 10, 90, 90), (20, 20, 80, 80), (30, 30, 70, 70)], 10000 - 6400 + 3600 - 1600),
        "collinear_hole_starts_91": ([sq, (10, 10, 30, 30), (10, 40, 30, 60), (10, 70, 30, 90)], 10000 - 3 * 400),
        "touching_holes_shared_edge": ([sq, (10, 10, 50, 50), (50, 10, 90, 50)], 10000 - 3200),
        "hole_touching_outer": ([sq, (0, 0, 50, 50)], 10000 - 2500),
        "tiny_hole_1e-3": ([sq, (50, 50, 50.001, 50.001)], 10000 - 1e-6),
    }
    for off in [(0, 0), (38_500_000, 3_400_000), (5e8, 5e8)]:
        for name, (shapes, exp) in geo.items():
            rows.append(areas_case(name, shapes, exp, off=off))

    # PDF: zero-length line + points (krilla #444) and coordinate clamp distortion
    td = tempfile.mkdtemp()
    doc = ezdxf.new("R2010"); msp = doc.modelspace()
    rect(msp, 0, 0, 100, 100)
    for i in range(10):
        msp.add_line((10 + 8 * i, 50), (10 + 8 * i, 50))  # zero-length "dots"
        msp.add_point((10 + 8 * i, 30))
    p = os.path.join(td, "dots.dxf"); doc.saveas(p)
    jpg, pdf = os.path.join(td, "dots.jpg"), os.path.join(td, "dots.pdf")
    rj, _ = cad("render", p, "-o", jpg, "--json"); rp, _ = cad("render", p, "-o", pdf, "--json")
    from PIL import Image
    row = {"case": "pdf_zero_length_and_points", "jpg_rc": rj["rc"], "pdf_rc": rp["rc"]}
    if rp["rc"] == 0:
        d, sz, im = pdf_ink(pdf)
        # dots band: rows around y=50 and y=30 relative to frame -> just compare against a frame-only PDF
        doc2 = ezdxf.new("R2010"); rect(doc2.modelspace(), 0, 0, 100, 100); p2 = os.path.join(td, "frame.dxf"); doc2.saveas(p2)
        pdf2 = os.path.join(td, "frame.pdf"); cad("render", p2, "-o", pdf2, "--json")
        d2, _, _ = pdf_ink(pdf2)
        row.update(pdf_dark=d, frame_only_dark=d2, dots_visible_in_pdf=d > d2 + 5)
    if rj["rc"] == 0:
        im = Image.open(jpg).convert("L"); d = sum(1 for v in im.getdata() if v < 128)
        doc2jpg = os.path.join(td, "frame.jpg"); cad("render", os.path.join(td, "frame.dxf"), "-o", doc2jpg, "--json")
        d2 = sum(1 for v in Image.open(doc2jpg).convert("L").getdata() if v < 128)
        row.update(jpg_dark=d, frame_only_jpg_dark=d2, dots_visible_in_jpg=d > d2 + 5)
    rows.append(row)

    # PDF/JPG clamp: long line across 5 far distances whose far end lies outside pixel clamps
    def slope_of(im):
        w, h = im.size
        pts = [(x, y) for y in range(int(0.2 * h), int(0.8 * h)) for x in range(int(0.25 * w), int(0.75 * w)) if im.getpixel((x, y)) < 128]
        if len(pts) < 10:
            return None
        n = len(pts); mx = sum(p[0] for p in pts) / n; my = sum(p[1] for p in pts) / n
        sxx = sum((p[0] - mx) ** 2 for p in pts); sxy = sum((p[0] - mx) * (p[1] - my) for p in pts)
        return round(-sxy / sxx, 4) if sxx else None

    for far in (150, 1_000, 10_000, 100_000, 10_000_000):
        doc = ezdxf.new("R2010"); msp = doc.modelspace()
        msp.add_line((0, 0), (far, far * 0.3))  # slope 0.3
        p = os.path.join(td, f"clamp_{far}.dxf"); doc.saveas(p)
        pdf = os.path.join(td, f"clamp_{far}.pdf"); jpg = os.path.join(td, f"clamp_{far}.jpg")
        rp, _ = cad("render", p, "-o", pdf, "--bbox", "0,0,100,100", "--json")
        rj, _ = cad("render", p, "-o", jpg, "--bbox", "0,0,100,100", "--json")
        row = {"case": f"pdf_clamp_long_line_slope0.3_far{far}", "far": far, "pdf_rc": rp["rc"], "jpg_rc": rj["rc"], "pdf_err": rp["err"][-200:]}
        if rp["rc"] == 0:
            _, _, im = pdf_ink(pdf); row["pdf_slope"] = slope_of(im)
        if rj["rc"] == 0:
            row["jpg_slope"] = slope_of(Image.open(jpg).convert("L"))
        rows.append(row)
    with open(OUT / "geom_traits.jsonl", "w") as fh:
        for r in rows:
            fh.write(json.dumps(r, ensure_ascii=False) + "\n")
    for r in rows:
        print(json.dumps(r, ensure_ascii=False))
    validate_geometry(rows)


if __name__ == "__main__":
    main()
