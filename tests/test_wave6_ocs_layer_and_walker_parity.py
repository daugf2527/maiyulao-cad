"""Wave 6 Stream C regression suite for core OCS normals, layer-0/empty inheritance,
canonical block-DAG expansion guards, text-width parity, and dimension `<>` substitution:

- #42: Canonical 3D Arbitrary Axis Algorithm OCS transformation across inspect / query /
       render / measure / audit / diff on 45-deg tilted extrusions and non-unit negative-Z normals.
- #47: Unified `effective_child_layer` inheritance & visibility across frozen layer "0",
       empty layer `""`, nested INSERT chains, and attached ATTRIBs across all 6 core verbs.
- #44: Unified `check_block_expand` 64-level (`MAX_BLOCK_DEPTH`) truncation boundary and
       case-insensitive self/mutual cycle guards across inspect / query / render / measure / audit / diff.
- #46 & #48: `estimate_cad_text_width` CJK/ASCII stitched-token width bounds and empty/associative
       dimension `<>` substitution parity.
"""
from __future__ import annotations

import json
import math
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest

REPO = Path(__file__).resolve().parents[1]


def _cli_bin() -> Path:
    for key in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        val = os.environ.get(key)
        if val and Path(val).is_file():
            return Path(val)
    dbg = REPO / "rust/cadpeek_rs/target/debug/maiyulao-cad"
    if dbg.is_file():
        return dbg
    return REPO / "rust/cadpeek_rs/target/release/maiyulao-cad"


def _run_cli(*args: str, timeout: float = 60.0) -> dict:
    env = os.environ.copy()
    for k in (
        "MAIYULAO_CAD_LOOP_BUDGET_MS",
        "CADPEEK_LOOP_BUDGET_MS",
        "MAIYULAO_CAD_LOOP_WORK_BUDGET",
        "CADPEEK_LOOP_WORK_BUDGET",
        "MAIYULAO_CAD_LOOP_MAX_CONTOURS",
        "CADPEEK_LOOP_MAX_CONTOURS",
    ):
        env.pop(k, None)
    cp = subprocess.run(
        [str(_cli_bin()), *args],
        capture_output=True,
        text=True,
        env=env,
        timeout=timeout,
    )
    assert cp.returncode == 0, (
        f"CLI failed ({cp.returncode}) args={args}\nstdout={cp.stdout}\nstderr={cp.stderr}"
    )
    return json.loads(cp.stdout)


def _norm_box(b: dict | list[float]) -> list[float]:
    if isinstance(b, dict):
        return [float(b["xmin"]), float(b["ymin"]), float(b["xmax"]), float(b["ymax"])]
    assert len(b) == 4
    return [float(v) for v in b]


def _assert_boxes_close(
    b1: dict | list[float],
    b2: dict | list[float],
    abs_tol: float = 1e-3,
) -> None:
    nb1 = _norm_box(b1)
    nb2 = _norm_box(b2)
    for a, b in zip(nb1, nb2):
        assert math.isfinite(a) and math.isfinite(b)
        assert a == pytest.approx(b, abs=abs_tol), f"bbox mismatch: {nb1} vs {nb2}"


def _autocad_arbitrary_axis_ocs_to_wcs_xy(
    normal: tuple[float, float, float],
    x: float,
    y: float,
    z: float,
) -> tuple[float, float]:
    """Independent reference implementation of the Autodesk DXF Arbitrary Axis Algorithm."""
    nx, ny, nz = normal
    length = math.sqrt(nx * nx + ny * ny + nz * nz)
    if length <= 1e-12:
        return x, y
    nx, ny, nz = nx / length, ny / length, nz / length
    cap = 1.0 / 64.0
    if abs(nx) < cap and abs(ny) < cap:
        # Ax = Wy x N = (0, 1, 0) x (nx, ny, nz) = (nz, 0, -nx)
        ax_x, ax_y, ax_z = nz, 0.0, -nx
    else:
        # Ax = Wz x N = (0, 0, 1) x (nx, ny, nz) = (-ny, nx, 0)
        ax_x, ax_y, ax_z = -ny, nx, 0.0
    alen = math.sqrt(ax_x * ax_x + ax_y * ax_y + ax_z * ax_z)
    ax_x, ax_y, ax_z = ax_x / alen, ax_y / alen, ax_z / alen
    # Ay = N x Ax
    ay_x = ny * ax_z - nz * ax_y
    ay_y = nz * ax_x - nx * ax_z
    wx = ax_x * x + ay_x * y + nx * z
    wy = ax_y * x + ay_y * y + ny * z
    return wx, wy


def _entity_type(ent: dict) -> str:
    return str(ent.get("etype") or ent.get("dxftype") or ent.get("type") or "")


# ---------------------------------------------------------------------------
# Issue #42: Canonical 3D tilted OCS normals & non-unit negative-Z extrusions
# ---------------------------------------------------------------------------


@pytest.mark.parametrize(
    "normal",
    [
        (0.0, 0.7071067811865476, 0.7071067811865476),
        (0.5, -0.5, -0.7071067811865476),
    ],
)
def test_issue42_tilted_45deg_ocs_normals_cross_pipeline_conservation(
    tmp_path: Path,
    normal: tuple[float, float, float],
) -> None:
    doc = ezdxf.new("R2013", units=4)
    blk = doc.blocks.new("TILT_SUB")
    blk.add_lwpolyline([(0.0, 0.0), (4.0, 0.0), (4.0, 3.0), (0.0, 3.0)], close=True)

    msp = doc.modelspace()
    # 1. Closed 10x8 LWPOLYLINE at OCS elevation = 12.0 on 45-deg tilted plane
    elev = 12.0
    ocs_rect = [(10.0, 20.0), (20.0, 20.0), (20.0, 28.0), (10.0, 28.0)]
    msp.add_lwpolyline(
        ocs_rect,
        close=True,
        dxfattribs={"elevation": elev, "extrusion": normal},
    )
    # 2. TEXT at OCS (15.0, 24.0, 6.0)
    txt_ocs = (15.0, 24.0, 6.0)
    msp.add_text(
        "TILT_PROBE",
        dxfattribs={"insert": txt_ocs, "height": 1.5, "extrusion": normal},
    )
    # 3. CIRCLE at OCS (-12.0, 8.0, 5.0), r = 4.0 (projects to ellipse with area pi*r^2*|Nz|)
    msp.add_circle((-12.0, 8.0, 5.0), radius=4.0, dxfattribs={"extrusion": normal})
    # 4. ARC & SOLID & HATCH & INSERT on the same tilted OCS plane
    msp.add_arc(
        (30.0, -10.0, 4.0),
        radius=5.0,
        start_angle=15.0,
        end_angle=135.0,
        dxfattribs={"extrusion": normal},
    )
    msp.add_solid(
        [(0.0, 0.0, 3.0), (3.0, 0.0, 3.0), (0.0, 2.0, 3.0), (3.0, 2.0, 3.0)],
        dxfattribs={"extrusion": normal},
    )
    hat = msp.add_hatch(dxfattribs={"extrusion": normal, "elevation": (0.0, 0.0, 5.0)})
    hat.paths.add_polyline_path([(0.0, 10.0), (5.0, 10.0), (5.0, 14.0), (0.0, 14.0)], is_closed=True)
    msp.add_blockref("TILT_SUB", (8.0, -6.0, 4.0), dxfattribs={"extrusion": normal})

    dxf_unit = tmp_path / "tilted_unit.dxf"
    doc.saveas(dxf_unit)

    # Also build an identical drawing with a non-unit scaled extrusion vector (0.1 * normal)
    scaled_normal = (normal[0] * 0.1, normal[1] * 0.1, normal[2] * 0.1)
    raw = dxf_unit.read_text(encoding="utf-8")
    for ent in doc.modelspace():
        if ent.dxf.hasattr("extrusion"):
            ent.dxf.extrusion = scaled_normal
    dxf_nonunit = tmp_path / "tilted_nonunit.dxf"
    doc.saveas(dxf_nonunit)
    assert raw != dxf_nonunit.read_text(encoding="utf-8")

    # Control drawing where extrusion is reset to standard +Z (must differ in topology diff!)
    for ent in doc.modelspace():
        if ent.dxf.hasattr("extrusion"):
            ent.dxf.extrusion = (0.0, 0.0, 1.0)
    dxf_flat = tmp_path / "flat_control.dxf"
    doc.saveas(dxf_flat)

    ins_u = _run_cli("inspect", str(dxf_unit), "--no-rotate", "--json")["inspect"]
    qry_u = _run_cli("query", str(dxf_unit), "--layout", "Model", "--include-points", "--json")
    meas_u = _run_cli("measure", str(dxf_unit), "--layout", "Model", "--no-rotate", "--json")
    aud_u = _run_cli("audit", str(dxf_unit), "--layout", "Model", "--no-rotate", "--json")
    rnd_u = _run_cli(
        "render",
        str(dxf_unit),
        "--layout",
        "Model",
        "-o",
        str(tmp_path / "tilted_u.png"),
        "--no-rotate",
        "--json",
    )

    # 1. Exact Arbitrary-Axis coordinate verification for TEXT & LWPOLYLINE
    exp_tx, exp_ty = _autocad_arbitrary_axis_ocs_to_wcs_xy(normal, *txt_ocs)
    ins_texts = [t for t in ins_u["texts"] if t["text"] == "TILT_PROBE"]
    assert len(ins_texts) == 1
    assert float(ins_texts[0]["x"]) == pytest.approx(exp_tx, abs=1e-2)
    assert float(ins_texts[0]["y"]) == pytest.approx(exp_ty, abs=1e-2)

    qry_texts = [e for e in qry_u["entities"] if e.get("text") == "TILT_PROBE"]
    assert len(qry_texts) == 1
    assert qry_texts[0]["points"][0] == pytest.approx([exp_tx, exp_ty], abs=1e-6)

    exp_rect_pts = [
        _autocad_arbitrary_axis_ocs_to_wcs_xy(normal, px, py, elev) for px, py in ocs_rect
    ]
    exp_rect_box = [
        min(p[0] for p in exp_rect_pts),
        min(p[1] for p in exp_rect_pts),
        max(p[0] for p in exp_rect_pts),
        max(p[1] for p in exp_rect_pts),
    ]
    qry_lw = [e for e in qry_u["entities"] if _entity_type(e) == "LWPOLYLINE" and not e.get("block_path")]
    assert len(qry_lw) == 1
    _assert_boxes_close(qry_lw[0]["bbox"], exp_rect_box, abs_tol=1e-5)

    # 2. Cross-verb conservation: inspect.bbox == render.bbox, measure == audit
    _assert_boxes_close(ins_u["bbox"], rnd_u["bbox"], abs_tol=1e-3)
    nz_unit = abs(normal[2]) / math.sqrt(sum(c * c for c in normal))
    # Disjoint closed loops: 10*8 rect (80) + r=4 circle (16*pi) + 4*3 block rect (12), all scaled by |Nz|
    expected_area = (80.0 + 16.0 * math.pi + 12.0) * nz_unit
    assert meas_u["total_net_area"] == pytest.approx(expected_area, rel=1e-3)
    assert aud_u["total_net_area_cad"] == pytest.approx(meas_u["total_net_area"], rel=1e-8)

    # 3. Non-unit scaled extrusion vector (0.1 * normal) must match unit normal 100% across all 6 verbs
    ins_n = _run_cli("inspect", str(dxf_nonunit), "--no-rotate", "--json")["inspect"]
    qry_n = _run_cli("query", str(dxf_nonunit), "--layout", "Model", "--json")
    meas_n = _run_cli("measure", str(dxf_nonunit), "--layout", "Model", "--no-rotate", "--json")
    aud_n = _run_cli("audit", str(dxf_nonunit), "--layout", "Model", "--no-rotate", "--json")
    rnd_n = _run_cli(
        "render",
        str(dxf_nonunit),
        "--layout",
        "Model",
        "-o",
        str(tmp_path / "tilted_n.png"),
        "--no-rotate",
        "--json",
    )
    diff_same = _run_cli("diff", str(dxf_unit), str(dxf_nonunit), "--no-rotate", "--json")

    _assert_boxes_close(ins_n["bbox"], ins_u["bbox"], abs_tol=1e-6)
    _assert_boxes_close(rnd_n["bbox"], rnd_u["bbox"], abs_tol=1e-6)
    assert meas_n["total_net_area"] == pytest.approx(meas_u["total_net_area"], rel=1e-12)
    assert aud_n["total_net_area_cad"] == pytest.approx(aud_u["total_net_area_cad"], rel=1e-12)
    assert len(qry_n["entities"]) == len(qry_u["entities"])
    assert diff_same["added"] == 0
    assert diff_same["removed"] == 0
    assert diff_same["modified"] == 0
    assert not diff_same["changes"]

    # 4. Topology diff MUST distinguish tilted OCS geometry from flat +Z geometry
    diff_vs_flat = _run_cli("diff", str(dxf_unit), str(dxf_flat), "--no-rotate", "--json")
    assert (
        diff_vs_flat["modified"] + diff_vs_flat["added"] + diff_vs_flat["removed"] >= 5
    ), f"topology diff failed to detect 45-deg OCS tilt: {diff_vs_flat}"


def test_issue42_nonunit_negative_z_diff_and_hatch_solid_parity(tmp_path: Path) -> None:
    paths: dict[float, Path] = {}
    for nz in (-0.1, -1.0, -2.5):
        doc = ezdxf.new("R2013", units=4)
        ext = (0.0, 0.0, nz)
        blk = doc.blocks.new("NEGZ_BLK")
        blk.add_lwpolyline([(0.0, 0.0), (5.0, 0.0), (5.0, 4.0), (0.0, 4.0)], close=True)

        msp = doc.modelspace()
        msp.add_text("NEGZ_TXT", dxfattribs={"insert": (4.0, 6.0, 0.0), "height": 1.0, "extrusion": ext})
        msp.add_arc((12.0, 3.0, 0.0), radius=4.0, start_angle=0.0, end_angle=90.0, dxfattribs={"extrusion": ext})
        msp.add_solid(
            [(2.0, 1.0, 0.0), (6.0, 1.0, 0.0), (2.0, 3.0, 0.0), (6.0, 3.0, 0.0)],
            dxfattribs={"extrusion": ext},
        )
        hat = msp.add_hatch(dxfattribs={"extrusion": ext})
        hat.paths.add_polyline_path([(8.0, 0.0), (11.0, 0.0), (11.0, 3.0), (8.0, 3.0)], is_closed=True)
        msp.add_blockref("NEGZ_BLK", (15.0, 10.0, 0.0), dxfattribs={"extrusion": ext, "rotation": 30.0})

        p = tmp_path / f"negz_{str(nz).replace('-', 'm').replace('.', '_')}.dxf"
        doc.saveas(p)
        paths[nz] = p

    base_p = paths[-1.0]
    base_ins = _run_cli("inspect", str(base_p), "--no-rotate", "--json")["inspect"]
    base_meas = _run_cli("measure", str(base_p), "--layout", "Model", "--no-rotate", "--json")

    for nz in (-0.1, -2.5):
        cur_p = paths[nz]
        cur_ins = _run_cli("inspect", str(cur_p), "--no-rotate", "--json")["inspect"]
        cur_rnd = _run_cli(
            "render",
            str(cur_p),
            "--layout",
            "Model",
            "-o",
            str(tmp_path / f"{cur_p.stem}.png"),
            "--no-rotate",
            "--json",
        )
        cur_meas = _run_cli("measure", str(cur_p), "--layout", "Model", "--no-rotate", "--json")
        cur_aud = _run_cli("audit", str(cur_p), "--layout", "Model", "--no-rotate", "--json")
        diff_res = _run_cli("diff", str(base_p), str(cur_p), "--no-rotate", "--json")

        _assert_boxes_close(cur_ins["bbox"], base_ins["bbox"], abs_tol=1e-6)
        _assert_boxes_close(cur_ins["bbox"], cur_rnd["bbox"], abs_tol=1e-3)
        assert cur_meas["total_net_area"] == pytest.approx(base_meas["total_net_area"], rel=1e-12)
        assert cur_aud["total_net_area_cad"] == pytest.approx(cur_meas["total_net_area"], rel=1e-10)
        assert diff_res["added"] == 0
        assert diff_res["removed"] == 0
        assert diff_res["modified"] == 0


# ---------------------------------------------------------------------------
# Issue #47: Frozen layer "0" + empty layer `""` + nested INSERT + ATTRIB matrix
# ---------------------------------------------------------------------------


def _build_layer_inheritance_fixture(tmp_path: Path, use_empty_layer_token: bool) -> Path:
    doc = ezdxf.new("R2013", units=4)
    # Freeze layer "0"
    layer0 = doc.layers.get("0")
    layer0.freeze()
    doc.layers.add("L_VIS")
    l_frozen = doc.layers.add("L_FROZEN")
    l_frozen.freeze()
    # Placeholder layer rewritten to literal empty layer `8\n\n` when `use_empty_layer_token=True`
    doc.layers.add("EMPTY_SENTINEL")
    child_inherit_layer = "EMPTY_SENTINEL" if use_empty_layer_token else "0"

    # Leaf block:
    # - 10x10 rect on layer "0" (area 100) + TEXT "CHILD_ON_0" + linear DIMENSION
    # - 6x5 rect on empty/"0" layer (area 30) + TEXT "CHILD_ON_EMPTY"
    # - 20x20 rect on explicit frozen layer "L_FROZEN" (must stay hidden even inside visible INSERT!)
    leaf = doc.blocks.new("BLK_LEAF")
    leaf.add_lwpolyline([(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)], close=True, dxfattribs={"layer": "0"})
    leaf.add_text("CHILD_ON_0", dxfattribs={"insert": (1.0, 1.0, 0.0), "height": 1.0, "layer": "0"})
    dim = leaf.add_linear_dim(
        base=(0.0, 12.0),
        p1=(0.0, 10.0),
        p2=(10.0, 10.0),
        dxfattribs={"layer": child_inherit_layer},
    )
    dim.render()

    leaf.add_lwpolyline(
        [(20.0, 0.0), (26.0, 0.0), (26.0, 5.0), (20.0, 5.0)],
        close=True,
        dxfattribs={"layer": child_inherit_layer},
    )
    leaf.add_text(
        "CHILD_ON_EMPTY",
        dxfattribs={"insert": (21.0, 1.0, 0.0), "height": 1.0, "layer": child_inherit_layer},
    )
    leaf.add_lwpolyline(
        [(200.0, 200.0), (220.0, 200.0), (220.0, 220.0), (200.0, 220.0)],
        close=True,
        dxfattribs={"layer": "L_FROZEN"},
    )
    leaf.add_text(
        "CHILD_EXPLICIT_FROZEN",
        dxfattribs={"insert": (205.0, 205.0, 0.0), "height": 1.0, "layer": "L_FROZEN"},
    )

    # Middle block: inserts BLK_LEAF on layer "0" (which is frozen at top level, but inside L_VIS
    # must inherit L_VIS!), plus an attached ATTRIB on empty/"0" layer (regression for geometry_core:1678).
    outer = doc.blocks.new("BLK_OUTER")
    sub_ref = outer.add_blockref("BLK_LEAF", (0.0, 0.0, 0.0), dxfattribs={"layer": "0"})
    sub_ref.add_attrib(
        "TAG_INHERIT",
        "NESTED_ATTR_VISIBLE",
        insert=(2.0, 14.0, 0.0),
        dxfattribs={"height": 1.0, "layer": child_inherit_layer},
    )

    msp = doc.modelspace()
    # 1. Top-level geometry directly on frozen layer "0" -> MUST BE HIDDEN
    msp.add_lwpolyline(
        [(-100.0, -100.0), (-80.0, -100.0), (-80.0, -80.0), (-100.0, -80.0)],
        close=True,
        dxfattribs={"layer": "0"},
    )
    msp.add_text("TOP_ON_FROZEN_0", dxfattribs={"insert": (-95.0, -95.0, 0.0), "height": 1.0, "layer": "0"})

    # 2. INSERT of BLK_OUTER on frozen layer "0" -> MUST BE HIDDEN
    msp.add_blockref("BLK_OUTER", (-300.0, -300.0, 0.0), dxfattribs={"layer": "0"})

    # 3. INSERT of BLK_OUTER on frozen layer "L_FROZEN" -> MUST BE HIDDEN
    msp.add_blockref("BLK_OUTER", (300.0, 300.0, 0.0), dxfattribs={"layer": "L_FROZEN"})

    # 4. INSERT of BLK_OUTER on visible layer "L_VIS" -> MUST BE VISIBLE (inherits "L_VIS")
    vis_ref = msp.add_blockref("BLK_OUTER", (100.0, 50.0, 0.0), dxfattribs={"layer": "L_VIS"})
    vis_ref.add_attrib(
        "TOP_TAG",
        "TOP_ATTR_VISIBLE",
        insert=(102.0, 68.0, 0.0),
        dxfattribs={"height": 1.0, "layer": child_inherit_layer},
    )

    suffix = "empty" if use_empty_layer_token else "layer0"
    out_p = tmp_path / f"frozen0_matrix_{suffix}.dxf"
    doc.saveas(out_p)
    if use_empty_layer_token:
        # Rewrite entity group-8 `EMPTY_SENTINEL` records (not the LAYER table record name) to `""`
        lines = out_p.read_text(encoding="utf-8").splitlines()
        in_entities_or_blocks = False
        for i in range(len(lines) - 1):
            if lines[i].strip() == "2" and lines[i + 1].strip() in ("BLOCKS", "ENTITIES"):
                in_entities_or_blocks = True
            elif lines[i].strip() == "0" and lines[i + 1].strip() == "ENDSEC":
                in_entities_or_blocks = False
            if in_entities_or_blocks and lines[i].strip() == "8" and lines[i + 1].strip() == "EMPTY_SENTINEL":
                lines[i + 1] = ""
        out_p.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return out_p


def test_issue47_frozen_layer0_empty_layer_nested_insert_parity(tmp_path: Path) -> None:
    p_empty = _build_layer_inheritance_fixture(tmp_path, use_empty_layer_token=True)
    p_layer0 = _build_layer_inheritance_fixture(tmp_path, use_empty_layer_token=False)

    for p in (p_empty, p_layer0):
        ins = _run_cli("inspect", str(p), "--no-rotate", "--json")["inspect"]
        qry = _run_cli("query", str(p), "--layout", "Model", "--json")
        meas = _run_cli("measure", str(p), "--layout", "Model", "--no-rotate", "--json")
        aud = _run_cli("audit", str(p), "--layout", "Model", "--no-rotate", "--json")
        rnd = _run_cli(
            "render",
            str(p),
            "--layout",
            "Model",
            "-o",
            str(tmp_path / f"{p.stem}.png"),
            "--no-rotate",
            "--json",
        )

        # Cross-pipeline bbox & area conservation: only the 10x10 (100) + 6x5 (30) rects in L_VIS insert are visible
        _assert_boxes_close(ins["bbox"], rnd["bbox"], abs_tol=1e-3)
        assert meas["total_net_area"] == pytest.approx(130.0, rel=1e-6)
        assert aud["total_net_area_cad"] == pytest.approx(130.0, rel=1e-6)

        # Bounding box must stay strictly around the (100, 50) visible instance, never leaking (-300,-300) or (300,300)
        ib = _norm_box(ins["bbox"])
        assert ib[0] >= 95.0 and ib[1] >= 45.0
        assert ib[2] <= 135.0 and ib[3] <= 75.0

        ins_text_vals = {t["text"] for t in ins["texts"]}
        qry_text_vals = {e["text"] for e in qry["entities"] if e.get("text")}
        for must_have in ("CHILD_ON_0", "CHILD_ON_EMPTY", "NESTED_ATTR_VISIBLE", "TOP_ATTR_VISIBLE"):
            assert must_have in ins_text_vals, f"{must_have} missing from inspect.texts in {p.name}"
            assert must_have in qry_text_vals, f"{must_have} missing from query in {p.name}"
        for must_hide in ("TOP_ON_FROZEN_0", "CHILD_EXPLICIT_FROZEN"):
            assert must_hide not in ins_text_vals, f"{must_hide} leaked into inspect.texts in {p.name}"
            assert must_hide not in qry_text_vals, f"{must_hide} leaked into query in {p.name}"

        # Every visible entity in query must resolve to effective layer "L_VIS"
        for ent in qry["entities"]:
            assert ent["layer"] == "L_VIS", f"expected inherited layer L_VIS, got {ent}"

        # Audit dimension walk must also see the inherited dimension inside BLK_LEAF under frozen layer "0"
        assert aud["total_dims"] >= 1

    # Topology diff between empty-layer child entities and layer-"0" child entities MUST be 0 changes
    diff_res = _run_cli("diff", str(p_empty), str(p_layer0), "--no-rotate", "--json")
    assert diff_res["added"] == 0
    assert diff_res["removed"] == 0
    assert diff_res["modified"] == 0, f"topology hash diverged on empty-layer inheritance: {diff_res}"


# ---------------------------------------------------------------------------
# Issue #44: Canonical 64-level MAX_BLOCK_DEPTH boundary & case-insensitive cycles
# ---------------------------------------------------------------------------


def test_issue44_max_block_depth_64_exact_boundary_parity(tmp_path: Path) -> None:
    # 1. Exact 64-level chain (B01 -> ... -> B64, zero truncation): every verb sees B64 cleanly.
    doc64 = ezdxf.new("R2013", units=4)
    b64_ok = doc64.blocks.new("B64")
    b64_ok.add_lwpolyline([(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)], close=True)
    b64_ok.add_text("AT_DEPTH_64", dxfattribs={"insert": (1.0, 2.0, 0.0), "height": 1.5})
    for level in range(63, 0, -1):
        blk = doc64.blocks.new(f"B{level:02d}")
        blk.add_blockref(f"B{level + 1:02d}", (0.0, 0.0, 0.0))
    doc64.modelspace().add_blockref("B01", (0.0, 0.0, 0.0))
    p64 = tmp_path / "depth_64_clean.dxf"
    doc64.saveas(p64)

    ins64 = _run_cli("inspect", str(p64), "--no-rotate", "--json")["inspect"]
    meas64 = _run_cli("measure", str(p64), "--layout", "Model", "--no-rotate", "--json")
    aud64 = _run_cli("audit", str(p64), "--layout", "Model", "--no-rotate", "--json")
    rnd64 = _run_cli(
        "render",
        str(p64),
        "--layout",
        "Model",
        "-o",
        str(tmp_path / "depth64_clean.png"),
        "--no-rotate",
        "--json",
    )
    _assert_boxes_close(ins64["bbox"], rnd64["bbox"], abs_tol=1e-3)
    assert not meas64["degraded"]
    assert meas64["total_net_area"] == pytest.approx(100.0, rel=1e-6)
    assert aud64["total_net_area_cad"] == pytest.approx(100.0, rel=1e-6)

    # 2. 65-level chain (B01 -> ... -> B64 -> B65): B64 is preserved while B65 is truncated
    #    uniformly across inspect, query, render, measure, audit, and diff!
    doc = ezdxf.new("R2013", units=4)
    b65 = doc.blocks.new("B65")
    b65.add_lwpolyline(
        [(500.0, 500.0), (550.0, 500.0), (550.0, 550.0), (500.0, 550.0)],
        close=True,
    )
    b65.add_text("AT_DEPTH_65_BEYOND", dxfattribs={"insert": (505.0, 505.0, 0.0), "height": 2.0})

    b64 = doc.blocks.new("B64")
    b64.add_lwpolyline([(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)], close=True)
    b64.add_text("AT_DEPTH_64", dxfattribs={"insert": (1.0, 2.0, 0.0), "height": 1.5})
    b64.add_blockref("B65", (0.0, 0.0, 0.0))

    for level in range(63, 0, -1):
        blk = doc.blocks.new(f"B{level:02d}")
        blk.add_blockref(f"B{level + 1:02d}", (0.0, 0.0, 0.0))

    doc.modelspace().add_blockref("B01", (0.0, 0.0, 0.0))
    p = tmp_path / "depth_64_boundary.dxf"
    doc.saveas(p)

    ins = _run_cli("inspect", str(p), "--no-rotate", "--json")["inspect"]
    qry = _run_cli("query", str(p), "--layout", "Model", "--json")
    meas = _run_cli("measure", str(p), "--layout", "Model", "--no-rotate", "--json")
    aud = _run_cli("audit", str(p), "--layout", "Model", "--no-rotate", "--json")
    rnd = _run_cli(
        "render",
        str(p),
        "--layout",
        "Model",
        "-o",
        str(tmp_path / "depth64.png"),
        "--no-rotate",
        "--json",
    )
    diff_self = _run_cli("diff", str(p), str(p), "--no-rotate", "--json")

    _assert_boxes_close(ins["bbox"], rnd["bbox"], abs_tol=1e-3)
    ib = _norm_box(ins["bbox"])
    assert ib[2] <= 25.0 and ib[3] <= 25.0, f"depth-65 geometry leaked into bbox: {ib}"

    # Truncated drawing honestly flags degradation and preserves only B64's 10x10 perimeter (40.0) & 1 loop
    assert meas["degraded"] is True
    assert aud["degraded"] is True
    assert meas["total_net_area"] is None
    assert aud["total_net_area_cad"] is None
    assert meas["total_linear_length"] == pytest.approx(40.0, rel=1e-6)
    assert aud["closed_loops_count"] == 1

    ins_texts = {t["text"] for t in ins["texts"]}
    qry_texts = {e["text"] for e in qry["entities"] if e.get("text")}
    assert "AT_DEPTH_64" in ins_texts
    assert "AT_DEPTH_64" in qry_texts
    assert "AT_DEPTH_65_BEYOND" not in ins_texts
    assert "AT_DEPTH_65_BEYOND" not in qry_texts
    assert diff_self["modified"] == 0 and diff_self["added"] == 0 and diff_self["removed"] == 0


def test_issue44_case_insensitive_mutual_and_self_block_cycles(tmp_path: Path) -> None:
    doc = ezdxf.new("R2013", units=4)
    blk_a = doc.blocks.new("Cycle_Alpha")
    blk_a.add_lwpolyline([(0.0, 0.0), (8.0, 0.0), (8.0, 5.0), (0.0, 5.0)], close=True)
    blk_a.add_text("ALPHA_NODE", dxfattribs={"insert": (1.0, 1.0, 0.0), "height": 1.0})

    blk_b = doc.blocks.new("CYCLE_BETA")
    blk_b.add_lwpolyline([(20.0, 0.0), (26.0, 0.0), (26.0, 5.0), (20.0, 5.0)], close=True)
    blk_b.add_text("BETA_NODE", dxfattribs={"insert": (21.0, 1.0, 0.0), "height": 1.0})

    blk_self = doc.blocks.new("Self_Loop")
    blk_self.add_lwpolyline([(40.0, 0.0), (45.0, 0.0), (45.0, 4.0), (40.0, 4.0)], close=True)

    # Inject mixed-case mutual cycle (`Cycle_Alpha` -> `cycle_beta` -> `cYcLe_AlPhA`)
    # and mixed-case self cycle (`Self_Loop` -> `SELF_LOOP`) with non-zero translation offsets
    # so any failure to detect case-insensitive cycles immediately shifts bbox & multiplies area!
    blk_a.add_blockref("cycle_beta", (0.0, 0.0, 0.0))
    blk_b.add_blockref("CYCLE_ALPHA", (100.0, 100.0, 0.0))
    blk_self.add_blockref("SELF_LOOP", (100.0, 100.0, 0.0))

    msp = doc.modelspace()
    msp.add_blockref("Cycle_Alpha", (0.0, 0.0, 0.0))
    msp.add_blockref("Self_Loop", (0.0, 0.0, 0.0))

    p = tmp_path / "case_insensitive_cycles.dxf"
    doc.saveas(p)
    # Rewrite back-edge block names to distinct casing in raw DXF (`cYcLe_AlPhA`, `sElF_lOoP`)
    raw = p.read_text(encoding="utf-8")
    raw = raw.replace("2\nCYCLE_ALPHA\n10\n100.0", "2\ncYcLe_AlPhA\n10\n100.0")
    raw = raw.replace("2\nSELF_LOOP\n10\n100.0", "2\nsElF_lOoP\n10\n100.0")
    p.write_text(raw, encoding="utf-8")

    ins = _run_cli("inspect", str(p), "--no-rotate", "--json")["inspect"]
    qry = _run_cli("query", str(p), "--layout", "Model", "--json")
    meas = _run_cli("measure", str(p), "--layout", "Model", "--no-rotate", "--json")
    aud = _run_cli("audit", str(p), "--layout", "Model", "--no-rotate", "--json")
    rnd = _run_cli(
        "render",
        str(p),
        "--layout",
        "Model",
        "-o",
        str(tmp_path / "cycles.png"),
        "--no-rotate",
        "--json",
    )
    diff_self = _run_cli("diff", str(p), str(p), "--no-rotate", "--json")

    # Cycle_Alpha (perim 26) + CYCLE_BETA (perim 22) + Self_Loop (perim 18) = 66.0 & 3 loops exactly once!
    _assert_boxes_close(ins["bbox"], rnd["bbox"], abs_tol=1e-3)
    ib = _norm_box(ins["bbox"])
    assert ib[2] <= 50.0 and ib[3] <= 10.0, f"case-insensitive cycle escaped guard: {ib}"
    assert meas["degraded"] is True
    assert aud["degraded"] is True
    assert meas["total_net_area"] is None
    assert aud["total_net_area_cad"] is None
    assert meas["total_linear_length"] == pytest.approx(66.0, rel=1e-6)
    assert aud["closed_loops_count"] == 3
    assert len([e for e in qry["entities"] if e.get("text") == "ALPHA_NODE"]) == 1
    assert len([e for e in qry["entities"] if e.get("text") == "BETA_NODE"]) == 1
    assert diff_self["modified"] == 0 and diff_self["added"] == 0 and diff_self["removed"] == 0


# ---------------------------------------------------------------------------
# Issues #46 & #48: CJK stitched text width & associative `<>` dimension parity
# ---------------------------------------------------------------------------


def test_issue46_and_48_stitched_cjk_width_and_dimension_placeholder_parity(tmp_path: Path) -> None:
    doc = ezdxf.new("R2013", units=4)
    msp = doc.modelspace()
    msp.add_lwpolyline([(0.0, 0.0), (100.0, 0.0), (100.0, 60.0), (0.0, 60.0)], close=True)

    # 1. Adjacent split numeric/symbol single-character tokens (`STITCHED_TOKEN`) + CJK TEXT width
    for idx, ch in enumerate(["1", "2", "5", "0", "°"]):
        msp.add_text(ch, dxfattribs={"insert": (10.0 + idx * 2.4, 20.0, 0.0), "height": 4.0})
    msp.add_text("结构平面", dxfattribs={"insert": (10.0, 32.0, 0.0), "height": 4.0})

    # Associative dimensions with `<>` interpolation (horizontal + vertical)
    d1 = msp.add_linear_dim(base=(50.0, 68.0), p1=(0.0, 60.0), p2=(100.0, 60.0), text="L=<>mm")
    d1.render()
    d2 = msp.add_linear_dim(
        base=(108.0, 30.0), p1=(100.0, 0.0), p2=(100.0, 60.0), angle=90.0, text="<>"
    )
    d2.render()

    p = tmp_path / "text_width_and_dim_placeholder.dxf"
    doc.saveas(p)

    ins = _run_cli("inspect", str(p), "--no-rotate", "--json")["inspect"]
    qry = _run_cli("query", str(p), "--layout", "Model", "--json")
    rnd = _run_cli(
        "render",
        str(p),
        "--layout",
        "Model",
        "-o",
        str(tmp_path / "text_dim.png"),
        "--no-rotate",
        "--json",
    )

    _assert_boxes_close(ins["bbox"], rnd["bbox"], abs_tol=1e-3)

    stitched = [e for e in qry["entities"] if _entity_type(e) == "STITCHED_TOKEN"]
    assert stitched, "expected STITCHED_TOKEN for split numeric characters"
    tok = next(e for e in stitched if e.get("text") == "1250")
    tok_w = tok["bbox"][2] - tok["bbox"][0]
    # 4 ASCII digits at h=4.0, wf=0.85 -> 4 * 0.58 * 4.0 * 0.85 = 7.888
    assert 6.5 <= tok_w <= 10.0, f"unexpected stitched token width {tok_w}: {tok}"

    cjk_txt = next(e for e in qry["entities"] if e.get("text") == "结构平面")
    cjk_w = cjk_txt["bbox"][2] - cjk_txt["bbox"][0]
    # 4 CJK chars at h=4.0, wf=1.0 -> 4 * 0.96 * 4.0 = 15.36
    assert 12.0 <= cjk_w <= 18.0, f"unexpected CJK text width {cjk_w}: {cjk_txt}"

    dim_ents = [e for e in qry["entities"] if _entity_type(e) == "DIMENSION"]
    dim_texts = {e.get("text") for e in dim_ents}
    assert "L=100mm" in dim_texts
    assert "60" in dim_texts
    assert all("<>" not in (t or "") for t in dim_texts)


# ---------------------------------------------------------------------------
# Issue #1155: in-block constant ATTDEF anchor must use the full OCS normal + elevation
# ---------------------------------------------------------------------------


@pytest.mark.parametrize(
    "tag,normal",
    [
        ("CZ", (0.0, 0.0, 1.0)),  # positive control: standard +Z
        ("CNZ", (0.0, 0.0, -1.0)),  # positive control: mirrored -Z
        ("CX", (1.0, 0.0, 0.0)),  # normal in the WCS XY plane (z = 0)
        ("CT", (0.3, 0.4, 0.866)),  # oblique normal, non-zero X/Y components
        ("CTS", (0.03, 0.04, 0.0866)),  # same oblique direction, non-unit length
    ],
)
def test_issue1155_inspect_constant_attdef_full_ocs_normal_anchor(
    tmp_path: Path,
    tag: str,
    normal: tuple[float, float, float],
) -> None:
    ins_pt = (60.0, 10.0, 0.0)
    local = (3.0, 4.0, 2.0)  # ATTDEF group code 10 in its own OCS, non-zero elevation
    doc = ezdxf.new("R2010")
    blk = doc.blocks.new("B_" + tag)
    ad = blk.add_attdef(tag, local, dxfattribs={"height": 1.0, "flags": 2, "extrusion": normal})
    value = "VAL_" + tag
    ad.dxf.text = value
    blk.add_line((0.0, 0.0), (1.0, 0.0))
    # Constant attribute: AutoCAD emits no ATTRIB on the INSERT.
    doc.modelspace().add_blockref("B_" + tag, ins_pt)
    p = tmp_path / f"const_attdef_{tag}.dxf"
    doc.saveas(p)

    lx, ly = _autocad_arbitrary_axis_ocs_to_wcs_xy(normal, *local)
    exp_x, exp_y = ins_pt[0] + lx, ins_pt[1] + ly

    ins = _run_cli("inspect", str(p), "--no-rotate", "--json")["inspect"]
    hits = [t for t in ins["texts"] if t.get("text") == value]
    assert len(hits) == 1, hits
    assert float(hits[0]["x"]) == pytest.approx(exp_x, abs=1e-3)
    assert float(hits[0]["y"]) == pytest.approx(exp_y, abs=1e-3)

    # Cross-entry oracle: query must report the same anchor for the same constant ATTDEF.
    qry = _run_cli("query", str(p), "--layout", "Model", "--include-points", "--json")
    q_hits = [e for e in qry["entities"] if e.get("text") == value]
    assert len(q_hits) == 1, q_hits
    assert q_hits[0]["points"][0] == pytest.approx([exp_x, exp_y], abs=1e-3)
    assert float(hits[0]["x"]) == pytest.approx(q_hits[0]["points"][0][0], abs=1e-3)
    assert float(hits[0]["y"]) == pytest.approx(q_hits[0]["points"][0][1], abs=1e-3)
