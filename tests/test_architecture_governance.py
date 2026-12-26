"""Architecture Governance Regression Suite (A1-A5).

Locks in geometric kernel unity, honest certainty reporting across ModelSpace and PaperSpace
viewports, per-layer certainty isolation, structured mixed-loop attribution, and performance/
determinism invariants using self-contained synthetic DXFs (MIT-safe).
"""
from __future__ import annotations

import json
import math
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest

REPO_ROOT = Path(__file__).resolve().parent.parent


def _resolve_cli_bin() -> str:
    for env_key in ("MAIYULAO_CAD_BIN", "CAD_BIN"):
        val = os.environ.get(env_key)
        if val and Path(val).is_file():
            return val
    for candidate in (
        REPO_ROOT / "rust" / "cadpeek_rs" / "target" / "debug" / "maiyulao-cad",
        REPO_ROOT / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad",
    ):
        if candidate.is_file():
            return str(candidate)
    raise RuntimeError("maiyulao-cad binary not found; build debug CLI first.")


def _run_measure(dxf_path: Path, *extra_args: str, threads: int = 1) -> dict:
    cli = _resolve_cli_bin()
    env = dict(os.environ)
    env["RAYON_NUM_THREADS"] = str(threads)
    env.setdefault("CADPEEK_WORKING_SET_MB", "1536")
    proc = subprocess.run(
        [cli, "measure", str(dxf_path), "--json", *extra_args],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
        env=env,
    )
    res = json.loads(proc.stdout)
    assert res.get("ok"), f"measure failed: {res}"
    return res


def _close(a: float | None, b: float | None, rel_tol: float = 1e-8, abs_tol: float = 1e-7) -> bool:
    return a is not None and b is not None and math.isclose(a, b, rel_tol=rel_tol, abs_tol=abs_tol)


def _add_model_shape(msp, kind: str, overlap: bool) -> None:
    centers = [0.0, 10.0] if overlap else [0.0]
    for cx in centers:
        if kind == "C":
            msp.add_circle((cx, 0.0), 10.0)
        elif kind == "LW":
            msp.add_lwpolyline(
                [(cx + 10.0, 0.0, 0.0, 0.0, 1.0), (cx - 10.0, 0.0, 0.0, 0.0, 1.0)],
                close=True,
            )
        elif kind == "ARC":
            msp.add_arc((cx, 0.0), 10.0, 0.0, 180.0)
            msp.add_arc((cx, 0.0), 10.0, 180.0, 360.0)
        elif kind == "RECT":
            msp.add_lwpolyline(
                [(cx - 5.0, -5.0), (cx + 5.0, -5.0), (cx + 5.0, 5.0), (cx - 5.0, 5.0)],
                close=True,
            )
        else:
            raise ValueError(f"unknown kind: {kind}")


def _add_viewport(ps, vp_id: int, center_paper: tuple[float, float], size_paper: tuple[float, float], view_center: tuple[float, float], view_height: float):
    vp = ps.add_viewport(
        center=center_paper,
        size=size_paper,
        view_center_point=view_center,
        view_height=view_height,
    )
    vp.dxf.id = vp_id
    vp.dxf.status = 1
    return vp


def _build_viewport_case(tmp_path: Path, kind: str, variant: str) -> Path:
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 6
    msp = doc.modelspace()
    _add_model_shape(msp, kind, overlap=(variant == "overlap"))

    ps = doc.paperspace("Layout1")
    if variant == "full":
        _add_viewport(ps, 2, (50.0, 50.0), (40.0, 40.0), (0.0, 0.0), 40.0)
    elif variant == "half":
        _add_viewport(ps, 2, (50.0, 50.0), (20.0, 40.0), (10.0, 0.0), 40.0)
    elif variant == "twice":
        _add_viewport(ps, 2, (50.0, 50.0), (40.0, 40.0), (0.0, 0.0), 40.0)
        _add_viewport(ps, 3, (120.0, 50.0), (40.0, 40.0), (0.0, 0.0), 40.0)
    elif variant == "halves":
        _add_viewport(ps, 2, (40.0, 50.0), (20.0, 40.0), (-10.0, 0.0), 40.0)
        _add_viewport(ps, 3, (100.0, 50.0), (20.0, 40.0), (10.0, 0.0), 40.0)
    elif variant == "overlap":
        _add_viewport(ps, 2, (50.0, 50.0), (50.0, 40.0), (5.0, 0.0), 40.0)
    else:
        raise ValueError(f"unknown variant: {variant}")

    out = tmp_path / f"{kind}_{variant}.dxf"
    doc.saveas(str(out))
    return out


_VP_MATRIX = [
    (kind, variant)
    for kind in ("C", "LW", "ARC", "RECT")
    for variant in (
        ("full", "half", "twice", "halves")
        if kind == "RECT"
        else ("full", "half", "twice", "halves", "overlap")
    )
]


@pytest.mark.parametrize(("kind", "variant"), _VP_MATRIX)
def test_a1_viewport_certainty_never_falsely_claims_exact(
    tmp_path: Path, kind: str, variant: str
) -> None:
    """A1 gate: whenever a viewport curve area is discretized and deviates from analytic truth,
    neither per-viewport `model` nor `model_visible_union` may falsely claim `area_certainty == 'exact'`."""
    p = _build_viewport_case(tmp_path, kind, variant)
    res = _run_measure(p, "--layout", "Layout1")
    vps = res["viewports"]
    expected_count = 2 if variant in ("halves", "twice") else 1
    assert len(vps) == expected_count

    total = 100.0 if kind == "RECT" else 100.0 * math.pi
    if variant == "overlap":
        total = 200.0 * math.pi - 200.0 * math.acos(0.5) + 5.0 * math.sqrt(300.0)
    union_target = total / 2.0 if variant == "half" else total
    one_target = total / 2.0 if variant in ("half", "halves") else total

    def is_honest(obj: dict, target: float) -> bool:
        area = obj.get("total_net_area")
        cert = obj.get("area_certainty")
        return area is not None and (
            cert == "approximate" or (cert == "exact" and _close(area, target))
        )

    for vp in vps:
        assert is_honest(vp["model"], one_target), f"{kind}_{variant} vp dishonest: {vp['model']}"
    assert is_honest(
        res["model_visible_union"], union_target
    ), f"{kind}_{variant} union dishonest: {res['model_visible_union']}"


# ==============================================================================
# A2: Unified Curve, Contour, Stitching & Viewport Kernel Gates
# ==============================================================================


@pytest.mark.parametrize("kind", ("C", "LW", "ARC", "RECT"))
@pytest.mark.parametrize("variant", ("full", "twice", "halves"))
def test_a2_full_duplicate_complementary_viewports_match_modelspace_exact(
    tmp_path: Path, kind: str, variant: str
) -> None:
    """Unclipped full, duplicate (`twice`), and complementary (`halves` union) viewports must
    match ModelSpace analytically (rel_tol=1e-8) and preserve `exact` certainty."""
    p = _build_viewport_case(tmp_path, kind, variant)
    m = _run_measure(p, "--layout", "Model")
    ps = _run_measure(p, "--layout", "Layout1")
    assert _close(
        ps["model_visible_union"]["total_net_area"], m["total_net_area"]
    ), f"{kind}_{variant}: union {ps['model_visible_union']} vs model {m['total_net_area']}"
    assert ps["model_visible_union"]["area_certainty"] == "exact"
    if variant in ("full", "twice"):
        for vp in ps["viewports"]:
            assert _close(vp["model"]["total_net_area"], m["total_net_area"])
            assert vp["model"]["area_certainty"] == "exact"


@pytest.mark.parametrize("kind", ("C", "LW", "ARC"))
def test_a2_half_clipped_curve_viewports_high_precision_and_approximate(
    tmp_path: Path, kind: str
) -> None:
    """Partially clipped curve viewports must use unified AREA_REL_ERROR tessellation (rel < 1e-4,
    not 64-gon -0.16%) and honestly report `area_certainty == 'approximate'`."""
    p = _build_viewport_case(tmp_path, kind, "half")
    ps = _run_measure(p, "--layout", "Layout1")
    target = 50.0 * math.pi
    vp_m = ps["viewports"][0]["model"]
    assert vp_m["area_certainty"] == "approximate"
    assert math.isclose(vp_m["total_net_area"], target, rel_tol=1e-4, abs_tol=1e-5), (
        f"{kind}_half precision drifted: {vp_m}"
    )
    assert ps["model_visible_union"]["area_certainty"] == "approximate"
    assert math.isclose(
        ps["model_visible_union"]["total_net_area"], target, rel_tol=1e-4, abs_tol=1e-5
    )


def test_a2_concave_clip_window_does_not_trust_bbox_only(tmp_path: Path) -> None:
    """A square [0,10]x[0,10] whose bbox lies completely inside an L-shaped concave clip window's
    bbox [0,12]x[0,12] MUST be clipped against the notch [5,12]x[5,12] (area = 75, NOT 100)."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 6
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True)

    ps = doc.paperspace("Layout1")
    # L-shaped clip polygon in paper space mapped 1:1 to model space centered at (6, 6)
    vp = _add_viewport(ps, 2, (6.0, 6.0), (12.0, 12.0), (6.0, 6.0), 12.0)
    clip = ps.add_lwpolyline(
        [(0, 0), (12, 0), (12, 5), (5, 5), (5, 12), (0, 12)],
        close=True,
    )
    vp.dxf.clipping_boundary_handle = clip.dxf.handle
    vp.dxf.flags |= 0x10000  # non-rectangular clipping enabled

    p = tmp_path / "concave_vp.dxf"
    doc.saveas(str(p))
    res = _run_measure(p, "--layout", "Layout1")
    vp_m = res["viewports"][0]["model"]
    assert math.isclose(vp_m["total_net_area"], 75.0, rel_tol=1e-6, abs_tol=1e-6), (
        f"concave clip trusted bbox instead of exact polygon diff: {vp_m}"
    )
    assert vp_m["area_certainty"] == "exact"


def test_a2_holed_and_island_curves_in_full_and_half_viewports(tmp_path: Path) -> None:
    """Concentric outer R=10, hole R=6, island R=2:
    - Full viewport: exact 68*pi
    - Half viewport: high-precision approximate 34*pi"""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 6
    msp = doc.modelspace()
    for r in (10.0, 6.0, 2.0):
        msp.add_circle((0.0, 0.0), r)
    ps = doc.paperspace("Layout1")
    _add_viewport(ps, 2, (50.0, 50.0), (40.0, 40.0), (0.0, 0.0), 40.0)
    p_full = tmp_path / "holed_island_full.dxf"
    doc.saveas(str(p_full))
    res_full = _run_measure(p_full, "--layout", "Layout1")
    assert _close(res_full["viewports"][0]["model"]["total_net_area"], 68.0 * math.pi)
    assert res_full["viewports"][0]["model"]["area_certainty"] == "exact"

    doc2 = ezdxf.new("R2010")
    doc2.header["$INSUNITS"] = 6
    msp2 = doc2.modelspace()
    for r in (10.0, 6.0, 2.0):
        msp2.add_circle((0.0, 0.0), r)
    ps2 = doc2.paperspace("Layout1")
    _add_viewport(ps2, 2, (50.0, 50.0), (20.0, 40.0), (10.0, 0.0), 40.0)
    p_half = tmp_path / "holed_island_half.dxf"
    doc2.saveas(str(p_half))
    res_half = _run_measure(p_half, "--layout", "Layout1")
    vp_h = res_half["viewports"][0]["model"]
    assert vp_h["area_certainty"] == "approximate"
    assert math.isclose(vp_h["total_net_area"], 34.0 * math.pi, rel_tol=1e-4, abs_tol=1e-4), vp_h


def test_a2_overlapping_arcs_equivalence_and_hole_preservation(tmp_path: Path) -> None:
    """Explicit open-ARC semantics:
    1. Same-layer co-conic full-360 open ARC pairs reconstruct exact circles, matching CIRCLE &
       LWPOLYLINE on overlapping circles (`505.481393324`, `approximate`).
    2. Reconstructed open-ARC circle inside a rectangle STILL subtracts as an inner hole.
    3. Partial intersecting open ARCs (120-deg lens hole) do NOT trigger full-circle promotion and
       STILL subtract as a planar lens hole inside an outer rectangle."""
    target_union = 200.0 * math.pi - 200.0 * math.acos(0.5) + 5.0 * math.sqrt(300.0)
    areas = {}
    for kind in ("C", "LW", "ARC"):
        p = _build_viewport_case(tmp_path, kind, "overlap")
        m = _run_measure(p, "--layout", "Model")
        areas[kind] = m["total_net_area"]
        assert m["area_certainty"] == "approximate"
        assert math.isclose(m["total_net_area"], target_union, rel_tol=1e-5, abs_tol=1e-4), (kind, m)
    assert math.isclose(areas["C"], areas["LW"], rel_tol=1e-9, abs_tol=1e-9)
    assert math.isclose(areas["C"], areas["ARC"], rel_tol=1e-9, abs_tol=1e-9)

    # 2. Reconstructed full-ARC circle hole inside 40x40 square -> 1600 - 100*pi (exact)
    doc_hole = ezdxf.new("R2010")
    doc_hole.header["$INSUNITS"] = 6
    msp_h = doc_hole.modelspace()
    msp_h.add_lwpolyline([(-20, -20), (20, -20), (20, 20), (-20, 20)], close=True)
    msp_h.add_arc((0, 0), 10.0, 0.0, 180.0)
    msp_h.add_arc((0, 0), 10.0, 180.0, 360.0)
    p_hole = tmp_path / "arc_circle_hole.dxf"
    doc_hole.saveas(str(p_hole))
    r_hole = _run_measure(p_hole, "--layout", "Model")
    assert _close(r_hole["total_net_area"], 1600.0 - 100.0 * math.pi)
    assert r_hole["area_certainty"] == "exact"

    # 3. Non-full partial intersecting ARCs forming a lens hole inside 40x40 square
    doc_lens = ezdxf.new("R2010")
    doc_lens.header["$INSUNITS"] = 6
    msp_l = doc_lens.modelspace()
    msp_l.add_lwpolyline([(-20, -20), (20, -20), (20, 20), (-20, 20)], close=True)
    # Two 120-degree arcs from centers (-5, 0) and (+5, 0) of radius 10 meeting at (0, +/-5*sqrt(3))
    msp_l.add_arc((-5, 0), 10.0, -60.0, 60.0)
    msp_l.add_arc((5, 0), 10.0, 120.0, 240.0)
    p_lens = tmp_path / "arc_lens_hole.dxf"
    doc_lens.saveas(str(p_lens))
    r_lens = _run_measure(p_lens, "--layout", "Model")
    lens_area = 2.0 * (100.0 * math.pi / 3.0 - 50.0 * math.sqrt(3.0) / 2.0)
    assert math.isclose(r_lens["total_net_area"], 1600.0 - lens_area, rel_tol=1e-3, abs_tol=0.1), (
        f"lens hole not subtracted properly: got {r_lens['total_net_area']} vs {1600.0 - lens_area}"
    )


# ==============================================================================
# A3: Per-Layer Certainty Isolation, Structured Loop Attribution & Diagnostics
# ==============================================================================


def test_a3_per_layer_certainty_isolation_and_global_missing_xref_override(tmp_path: Path) -> None:
    """A3 gate:
    1. A pure-line rectangle on layer A must stay `exact` even when distant layer B has
       overlapping circles (`approximate`).
    2. When an inserted XREF is missing (document completeness degradation), BOTH layers A and B
       must clear `closed_area` and downgrade to `partial` with `area_m2_unavailable_reason == 'missing_xrefs'`."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 6
    doc.layers.add("A")
    doc.layers.add("B")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True, dxfattribs={"layer": "A"})
    msp.add_circle((500, 0), 10.0, dxfattribs={"layer": "B"})
    msp.add_circle((510, 0), 10.0, dxfattribs={"layer": "B"})
    p = tmp_path / "layers_local_cert.dxf"
    doc.saveas(str(p))

    full = _run_measure(p, "--layout", "Model")
    only_a = _run_measure(p, "--layout", "Model", "--layer", "A")
    row_a = next(r for r in full["by_layer"] if r["layer"] == "A")
    row_b = next(r for r in full["by_layer"] if r["layer"] == "B")

    assert full["area_certainty"] == "approximate"
    assert only_a["area_certainty"] == "exact"
    assert row_a["area_certainty"] == "exact", f"layer A polluted by distant B: {row_a}"
    assert _close(row_a["closed_area"], only_a["total_net_area"])
    assert row_b["area_certainty"] == "approximate"

    # Now add a missing inserted XREF -> document-level completeness must override ALL layers.
    doc.add_xref_def(filename="does_not_exist_a3.dxf", name="MISSING_XREF_A3")
    msp.add_blockref("MISSING_XREF_A3", (0, 0))
    p_xref = tmp_path / "layers_local_cert_missing_xref.dxf"
    doc.saveas(str(p_xref))

    full_x = _run_measure(p_xref, "--layout", "Model")
    assert full_x["total_net_area"] is None
    assert full_x["area_certainty"] == "partial"
    assert full_x["area_m2_unavailable_reason"] == "missing_xrefs"
    for r in full_x["by_layer"]:
        assert r["closed_area"] is None
        assert r["area_certainty"] == "partial"


def test_a3_mixed_layer_name_vs_cross_layer_stitched_origin_disambiguation(tmp_path: Path) -> None:
    """A3 gate: real layer literally named `MIXED` (4 lines) vs cross-layer A+B stitched loop
    must expose distinct `layer_kind` (`single` vs `mixed`) and traceable `source_layers`."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 6
    for ly in ("MIXED", "A", "B"):
        doc.layers.add(ly)
    msp = doc.modelspace()
    # Real MIXED layer square [0,10]x[0,10]
    for p0, p1 in [((0, 0), (10, 0)), ((10, 0), (10, 10)), ((10, 10), (0, 10)), ((0, 10), (0, 0))]:
        msp.add_line(p0, p1, dxfattribs={"layer": "MIXED"})
    # Cross-layer A+B square [100,110]x[0,10]
    msp.add_line((100, 0), (110, 0), dxfattribs={"layer": "A"})
    msp.add_line((110, 0), (110, 10), dxfattribs={"layer": "A"})
    msp.add_line((110, 10), (100, 10), dxfattribs={"layer": "B"})
    msp.add_line((100, 10), (100, 0), dxfattribs={"layer": "B"})
    p = tmp_path / "same_source_a3.dxf"
    doc.saveas(str(p))

    res = _run_measure(p, "--layout", "Model", "--loops")
    loops = res["loops"]
    assert len(loops) == 2
    by_kind = {lp["layer_kind"]: lp for lp in loops}
    assert set(by_kind.keys()) == {"single", "mixed"}
    assert by_kind["single"]["layer"] == "MIXED"
    assert by_kind["single"]["source"] == "stitched_segments"
    assert by_kind["single"].get("source_layers", []) == []
    assert by_kind["mixed"]["layer"] == "MIXED"
    assert by_kind["mixed"]["source"] == "stitched_segments"
    assert by_kind["mixed"]["source_layers"] == ["A", "B"]


def _traced_area(path: Path, trace: Path, *args: str, threads: int = 1):
    command, *options = args
    result = subprocess.run(
        [_resolve_cli_bin(), command, str(path), "--json", *options],
        check=True, capture_output=True, text=True, timeout=30,
        env=dict(os.environ, RAYON_NUM_THREADS=str(threads), CADPEEK_TRACE_JSONL=str(trace)),
    )
    events = [json.loads(line) for line in trace.read_text().splitlines()]
    return json.loads(result.stdout), [e for e in events if e["node"].startswith("area.")]


def test_a4_layer_jobs_match_isolated_input_and_skip_unused_work(tmp_path: Path) -> None:
    doc = ezdxf.new("R2010")
    m = doc.modelspace()
    for layer in ("A", "B"):
        doc.layers.add(layer)
    for i in range(80):
        x = 30 * i
        points = [(x, 0), (x + 10, 0), (x + 10, 10), (x, 10), (x, 0)]
        for a, b in zip(points, points[1:]):
            m.add_line(a, b, dxfattribs={"layer": "AB"[i % 2]})
    path = tmp_path / "components.dxf"
    doc.saveas(path)
    _, events = _traced_area(path, tmp_path / "disjoint", "measure")
    summary = next(e["data"] for e in events if e["node"] == "area.loops_summary")
    assert summary["restitch_segs"] == 0
    # Only the first rectangle shares a component with a foreign edge.
    m.add_line((5, -2), (5, 12), dxfattribs={"layer": "B"})
    doc.saveas(path)
    reference = None
    for threads in (1, 4, 16):
        result, events = _traced_area(path, tmp_path / str(threads), "measure", threads=threads)
        summary = next(e["data"] for e in events if e["node"] == "area.loops_summary")
        assert summary["compute_per_layer"]
        assert (summary["restitch_layers"], summary["restitch_segs"]) == (1, 4)
        areas = {r["layer"]: r["closed_area"] for r in result["by_layer"]}
        assert areas == {"A": 4000, "B": 4000}
        assert result["total_net_area"] == 8000
        snapshot = (result["area_certainty"], result["by_layer"])
        if reference is None:
            reference = snapshot
        assert snapshot == reference

    for command in (("measure", "--loops"), ("audit",)):
        result, events = _traced_area(path, tmp_path / (command[0] + ".log"), *command)
        summaries = [e["data"] for e in events if e["node"] == "area.loops_summary"]
        assert summaries
        for summary in summaries:
            assert not summary["compute_per_layer"]
            assert summary["restitch_segs"] == 0
            assert summary["overlay_calls"] == 1
        assert result.get("total_net_area", result.get("total_net_area_cad")) == 8000


def test_a4_prepare_once_per_visibility_set(tmp_path: Path) -> None:
    path = _build_viewport_case(tmp_path, "LW", "halves")
    result, events = _traced_area(path, tmp_path / "vp.log", "measure", "--layout", "Layout1")
    viewport = [e["data"] for e in events if e["node"] == "area.viewport_summary"]
    assert viewport == [{"viewports": 2, "preparations": 1, "peak_sets": 1}]
    assert _close(result["model_visible_union"]["total_net_area"], 100 * math.pi)


def test_a5_explicit_model_layout_accepts_case_variants(tmp_path: Path) -> None:
    path = _build_viewport_case(tmp_path, "RECT", "full")
    reference = _run_measure(path, "--layout", "Model")
    for name in ("MODEL", "model"):
        value = _run_measure(path, "--layout", name)
        assert value["active_layout"] == reference["active_layout"]
        assert value["total_net_area"] == reference["total_net_area"] == 100
        assert value["layout_selection_reason"] == "explicit_arg"


@pytest.mark.parametrize("options", [[], ["--instances"], ["--layout", "all"]])
def test_query_reuses_document_without_global_cache(tmp_path, options):
    path = _build_viewport_case(tmp_path, "RECT", "full")
    trace = tmp_path / "reads.jsonl"
    proc = subprocess.run(
        [_resolve_cli_bin(), "query", str(path), "--json", *options],
        text=True, capture_output=True, check=True, timeout=30,
        env=dict(os.environ, CADPEEK_DOC_CACHE_MB="0", CADPEEK_TRACE_JSONL=str(trace)),
    )
    result = json.loads(proc.stdout)
    assert result["ok"] and result["snapshot_version"]
    nodes = [json.loads(line)["node"] for line in trace.read_text().splitlines()]
    assert nodes.count("dwg.recover") == 1, nodes


@pytest.mark.parametrize("options", [[], ["--loops"]])
def test_a6_measure_shares_doc_without_global_cache(tmp_path, monkeypatch, options):
    path = _build_viewport_case(tmp_path, "RECT", "full")
    trace = tmp_path / "reads.jsonl"
    monkeypatch.setenv("CADPEEK_DOC_CACHE_MB", "0")
    monkeypatch.setenv("CADPEEK_TRACE_JSONL", str(trace))
    value = _run_measure(path, "--layout", "Model", *options)
    assert value["total_net_area"] == 100
    nodes = [json.loads(line)["node"] for line in trace.read_text().splitlines()]
    assert nodes.count("dwg.recover") == 1, nodes
