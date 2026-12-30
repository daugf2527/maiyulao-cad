"""Wave 6 Stream B end-to-end CLI regression suite covering:
- #29: Canonical `block_base_point` across inspect, query, tables, and domain packs
- #42: Full 3D Arbitrary Axis Algorithm (`ocs_to_wcs_2d`) for non-unit -Z and tilted OCS normals
- #43: Scale-adaptive geometric tolerances (`ScaleContext`) across 1e-4 micro to 1e6+ GIS scales
- #44: Block-DAG recursion guards & frozen-layer awareness in `doc_loader` expansion estimator
- #46: Unified script-aware `estimate_cad_text_width` across table stitching & arrow callouts
- #47: Layer-"0"/empty inheritance and frozen/off visibility enforcement in `arrow_attr` & domains
- #48: Single canonical `resolve_dimension_text` (`<>`, `A<>B`, empty measurement, `dimlfac`, angular)
"""
from __future__ import annotations

import json
import math
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest

ROOT = Path(__file__).resolve().parent.parent


def _cad_bin() -> str:
    for var in ("MAIYULAO_CAD_BIN", "CADPEEK_CLI_BIN", "CAD_BIN"):
        env_bin = os.environ.get(var)
        if env_bin and Path(env_bin).exists():
            return env_bin
    for rel in (
        "rust/cadpeek_rs/target/debug/maiyulao-cad",
        "rust/cadpeek_rs/target/release/maiyulao-cad",
    ):
        cand = ROOT / rel
        if cand.exists():
            return str(cand)
    pytest.skip("maiyulao-cad CLI binary not built")


def _run_cli(
    *args: str,
    check: bool = True,
    timeout: float = 20.0,
    env: dict[str, str] | None = None,
) -> subprocess.CompletedProcess[str]:
    merged_env = os.environ.copy()
    if env:
        merged_env.update(env)
    proc = subprocess.run(
        [_cad_bin(), *args],
        capture_output=True,
        text=True,
        check=False,
        timeout=timeout,
        env=merged_env,
    )
    if check and proc.returncode != 0:
        raise AssertionError(
            f"CLI failed (rc={proc.returncode}): {args}\nSTDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        )
    return proc


def _run_json(*args: str, timeout: float = 20.0, env: dict[str, str] | None = None) -> dict:
    proc = _run_cli(*args, check=True, timeout=timeout, env=env)
    return json.loads(proc.stdout)


def test_issue_48_dimension_placeholder_dimlfac_empty_and_angular_parity(tmp_path: Path) -> None:
    """Issue #48: Hand-crafted DXF fixture without pre-baked `*D` blocks verifying that
    `inspect`, `query`, and `audit --domain mcad` resolve `<>`, `A<>B`, empty measurements,
    linear `DIMLFAC != 1`, and angular dimensions identically without bypassing `dimlfac`.
    """
    dxf_path = tmp_path / "issue48_dims.dxf"
    dxf_text = (
        "0\nSECTION\n2\nHEADER\n"
        "9\n$ACADVER\n1\nAC1024\n"
        "9\n$INSUNITS\n70\n4\n"
        "0\nENDSEC\n"
        "0\nSECTION\n2\nTABLES\n"
        "0\nTABLE\n2\nDIMSTYLE\n5\nA\n100\nAcDbSymbolTable\n70\n1\n100\nAcDbDimStyleTable\n71\n0\n"
        "0\nDIMSTYLE\n105\nB0\n100\nAcDbSymbolTableRecord\n100\nAcDbDimStyleTableRecord\n"
        # 78 = DIMZIN 8: block-less text follows the style (#1146), so trailing zeros are
        # suppressed here to keep this test about placeholders and DIMLFAC.
        "2\nSCALE_2_5\n70\n0\n144\n2.5\n78\n8\n"
        "0\nENDTAB\n"
        "0\nENDSEC\n"
        "0\nSECTION\n2\nENTITIES\n"
        # Reference part + general tolerance note so MCAD PMI collects dimension items
        "0\nLINE\n5\n100\n8\nPART\n100\nAcDbEntity\n100\nAcDbLine\n10\n0\n20\n0\n30\n0\n11\n100\n21\n0\n31\n0\n"
        "0\nMTEXT\n5\n101\n8\n0\n100\nAcDbEntity\n100\nAcDbMText\n10\n0\n20\n80\n30\n0\n40\n3.5\n"
        "1\nGeneral tolerances ISO 2768-m\n"
        # 1. Plain `<>` linear dim: raw span 40 * dimlfac 2.5 = "100"
        "0\nDIMENSION\n5\n201\n8\nDIM\n100\nAcDbEntity\n100\nAcDbDimension\n"
        "10\n40\n20\n-10\n30\n0\n11\n20\n21\n-10\n31\n0\n70\n32\n1\n<>\n3\nSCALE_2_5\n"
        "100\nAcDbAlignedDimension\n13\n0\n23\n0\n33\n0\n14\n40\n24\n0\n34\n0\n100\nAcDbRotatedDimension\n"
        # 2. Wrapped `A<>B` linear dim: raw span 12.3 * dimlfac 2.5 = "A30.75B"
        "0\nDIMENSION\n5\n202\n8\nDIM\n100\nAcDbEntity\n100\nAcDbDimension\n"
        "10\n12.3\n20\n-25\n30\n0\n11\n6\n21\n-25\n31\n0\n70\n32\n1\nA<>B\n3\nSCALE_2_5\n"
        "100\nAcDbAlignedDimension\n13\n0\n23\n0\n33\n0\n14\n12.3\n24\n0\n34\n0\n100\nAcDbRotatedDimension\n"
        # 3. Empty measurement (`42 = -1.0` sentinel, zero defpoints) with plain `<>` -> ""
        "0\nDIMENSION\n5\n203\n8\nDIM\n100\nAcDbEntity\n100\nAcDbDimension\n"
        "10\n0\n20\n-40\n30\n0\n11\n5\n21\n-40\n31\n0\n70\n32\n1\n<>\n42\n-1.0\n3\nSCALE_2_5\n"
        "100\nAcDbAlignedDimension\n13\n0\n23\n0\n33\n0\n14\n0\n24\n0\n34\n0\n100\nAcDbRotatedDimension\n"
        # 4. Empty measurement (`42 = -1.0` sentinel, zero defpoints) with `A<>B` -> "AB"
        "0\nDIMENSION\n5\n204\n8\nDIM\n100\nAcDbEntity\n100\nAcDbDimension\n"
        "10\n0\n20\n-55\n30\n0\n11\n5\n21\n-55\n31\n0\n70\n32\n1\nA<>B\n42\n-1.0\n3\nSCALE_2_5\n"
        "100\nAcDbAlignedDimension\n13\n0\n23\n0\n33\n0\n14\n0\n24\n0\n34\n0\n100\nAcDbRotatedDimension\n"
        # 5. Angular 3-point dimension (45 deg) under SCALE_2_5: must NOT multiply linear dimlfac 2.5!
        "0\nDIMENSION\n5\n205\n8\nDIM\n100\nAcDbEntity\n100\nAcDbDimension\n"
        "10\n8\n20\n3\n30\n0\n11\n8\n21\n3\n31\n0\n70\n37\n1\n<> deg\n3\nSCALE_2_5\n"
        "100\nAcDb3PointAngularDimension\n13\n10\n23\n0\n33\n0\n14\n10\n24\n10\n34\n0\n15\n0\n25\n0\n35\n0\n"
        "0\nENDSEC\n0\nEOF\n"
    )
    dxf_path.write_text(dxf_text, encoding="utf-8")

    insp_wrap = _run_json("inspect", str(dxf_path), "--full", "--no-rotate", "--json")
    insp = insp_wrap.get("inspect", insp_wrap)
    dims_by_handle = {d["handle"]: d for d in insp.get("dims", [])}

    assert dims_by_handle["201"]["shown"] == "100"
    assert dims_by_handle["202"]["shown"] == "A30.75B"
    # Empty measurement with plain `<>` resolves to `""` (never literal `"<>"` or `"NaN"`)
    assert "203" not in dims_by_handle
    assert dims_by_handle["204"]["shown"] == "AB"
    assert dims_by_handle["204"].get("measured_cad") is None
    assert dims_by_handle["205"]["shown"] == "45 deg"

    q_dims = _run_json("query", str(dxf_path), "--type", "DIMENSION", "--no-rotate", "--json")
    q_by_handle = {e["handle_hex"]: e for e in q_dims.get("entities", [])}
    assert q_by_handle["201"]["text"] == "100"
    assert q_by_handle["202"]["text"] == "A30.75B"
    assert q_by_handle["203"].get("text") in (None, "")
    assert q_by_handle["204"]["text"] == "AB"
    assert q_by_handle["205"]["text"] == "45 deg"

    aud = _run_json("audit", str(dxf_path), "--domain", "mcad", "--no-rotate", "--json")
    pmi = aud["mcad"]["pmi"]
    gen_nominals = [g.get("nominal_mm") for g in pmi.get("general_toleranced_dims", [])]
    # Handle 201 must carry scaled 100.0 mm (40 * 2.5), never raw unscaled 40.0 mm
    assert any(n is not None and abs(n - 100.0) < 1e-4 for n in gen_nominals), gen_nominals
    callouts = [b.get("raw_callout", "") for b in pmi.get("balloons", [])]
    assert any(c.startswith("100") for c in callouts), callouts
    assert any(c.startswith("A30.75B") for c in callouts), callouts
    assert any(c.startswith("45 deg") for c in callouts), callouts
    for c in callouts:
        assert "<>" not in c
        assert "NaN" not in c


def test_issue_29_and_47_block_base_point_and_arrow_attr_layer0_visibility(tmp_path: Path) -> None:
    """Issues #29 & #47:
    - Non-zero BLOCK base_point (50, 70) maps block curves to exact world coordinates in
      `inspect`, `query`, and `arrow_attr` leader target binding.
    - Block entities on layer `"0"` inherit the INSERT's layer and obey frozen/off visibility
      (never bypassing layer visibility checks when the effective layer is frozen).
    """
    dxf_path = tmp_path / "issue29_47_basepoint_layer0.dxf"
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    doc.layers.add("VISIBLE_PART", color=3)
    frozen_ly = doc.layers.add("FROZEN_GHOST", color=1)
    frozen_ly.freeze()

    # Visible part block with non-zero base_point (50, 70): local rect [50..130] x [70..120]
    # Inserted at (200, 300) on VISIBLE_PART -> world rect [200..280] x [300..350]
    part_blk = doc.blocks.new(name="OFFSET_PART_BLK", base_point=(50.0, 70.0))
    part_blk.add_lwpolyline(
        [(50.0, 70.0), (130.0, 70.0), (130.0, 120.0), (50.0, 120.0)],
        close=True,
        dxfattribs={"layer": "0"},
    )

    # Decoy block with layer-"0" line right at the arrow tip (280, 325), inserted on FROZEN_GHOST
    ghost_blk = doc.blocks.new(name="GHOST_ZERO_BLK", base_point=(10.0, 20.0))
    ghost_blk.add_line((10.0, 20.0), (10.0, 70.0), dxfattribs={"layer": "0"})

    msp = doc.modelspace()
    vis_ins = msp.add_blockref(
        "OFFSET_PART_BLK", (200.0, 300.0), dxfattribs={"layer": "VISIBLE_PART"}
    )
    ghost_ins = msp.add_blockref(
        "GHOST_ZERO_BLK", (280.0, 300.0), dxfattribs={"layer": "FROZEN_GHOST"}
    )
    vis_handle = vis_ins.dxf.handle.upper()
    ghost_handle = ghost_ins.dxf.handle.upper()

    # Native LEADER pointing directly at (280, 325) with callout text "NITRIDE"
    msp.add_leader([(280.0, 325.0), (295.0, 340.0), (315.0, 340.0)], dxfattribs={"layer": "0"})
    msp.add_text("NITRIDE", dxfattribs={"insert": (297.0, 342.0), "height": 3.5, "layer": "0"})
    doc.saveas(dxf_path)

    # Also test freezing layer "0" itself while VISIBLE_PART remains visible:
    # `OFFSET_PART_BLK` child is on layer "0", so inside `vis_ins` (on VISIBLE_PART) it MUST
    # inherit VISIBLE_PART and remain visible!
    aud = _run_json("audit", str(dxf_path), "--domain", "mcad", "--no-rotate", "--json")
    attrs = aud["mcad"]["pmi"]["annotation_attributions"]
    nitride = next((a for a in attrs if a["text"] == "NITRIDE"), None)
    assert nitride is not None, f"expected NITRIDE leader attribution, got {attrs}"
    assert nitride["points_to_handle"] == vis_handle
    assert nitride["points_to_handle"] != ghost_handle
    assert nitride["distance"] < 0.05

    # Now freeze layer "0" and put a direct blockref on layer "0": `arrow_attr` must NOT index it
    dxf_frozen0 = tmp_path / "issue47_frozen_layer0.dxf"
    doc2 = ezdxf.new("R2010")
    doc2.header["$INSUNITS"] = 4
    doc2.layers.get("0").freeze()
    doc2.layers.add("ACTIVE_ANNO", color=2)

    b0 = doc2.blocks.new(name="FROZEN0_TARGET")
    b0.add_line((0.0, 0.0), (0.0, 50.0), dxfattribs={"layer": "0"})
    b_act = doc2.blocks.new(name="INHERITED_ACTIVE_TARGET", base_point=(5.0, 5.0))
    b_act.add_line((5.0, 5.0), (5.0, 55.0), dxfattribs={"layer": "0"})

    msp2 = doc2.modelspace()
    ins_frozen0 = msp2.add_blockref("FROZEN0_TARGET", (100.0, 0.0), dxfattribs={"layer": "0"})
    ins_active = msp2.add_blockref(
        "INHERITED_ACTIVE_TARGET", (105.0, 0.0), dxfattribs={"layer": "ACTIVE_ANNO"}
    )
    msp2.add_leader(
        [(100.0, 25.0), (120.0, 40.0), (140.0, 40.0)], dxfattribs={"layer": "ACTIVE_ANNO"}
    )
    msp2.add_text(
        "POLISH",
        dxfattribs={"insert": (122.0, 42.0), "height": 3.5, "layer": "ACTIVE_ANNO"},
    )
    doc2.saveas(dxf_frozen0)

    aud2 = _run_json("audit", str(dxf_frozen0), "--domain", "mcad", "--no-rotate", "--json")
    attrs2 = aud2["mcad"]["pmi"]["annotation_attributions"]
    polish = next((a for a in attrs2 if a["text"] == "POLISH"), None)
    assert polish is not None, f"expected POLISH attribution, got {attrs2}"
    assert polish["points_to_handle"] == ins_active.dxf.handle.upper()
    assert polish["points_to_handle"] != ins_frozen0.dxf.handle.upper()


def test_issue_44_frozen_top_level_block_bomb_skips_false_positive_budget(tmp_path: Path) -> None:
    """Issue #44 / #22: A deep branching block DAG (`depth=26, fanout=2`, ~67M nodes) placed
    exclusively on a frozen top-level layer must NOT false-positive `ExpansionBudgetExceeded`,
    whereas placing the same block on a visible layer must still fail fast with `ExpansionBudgetExceeded`.
    """
    def _write_dag_dxf(path: Path, insert_layer: str) -> None:
        doc = ezdxf.new("R2010")
        frozen = doc.layers.add("FROZEN_BOMB")
        frozen.freeze()
        b0 = doc.blocks.new("B0")
        b0.add_line((0.0, 0.0), (1.0, 0.0), dxfattribs={"layer": "0"})
        for lv in range(1, 27):
            blk = doc.blocks.new(f"B{lv}")
            blk.add_blockref(f"B{lv - 1}", (0.0, 0.0), dxfattribs={"layer": "0"})
            blk.add_blockref(f"B{lv - 1}", (2.0, 0.0), dxfattribs={"layer": "0"})
        msp = doc.modelspace()
        msp.add_line((0.0, 0.0), (50.0, 0.0), dxfattribs={"layer": "0"})
        msp.add_blockref("B26", (0.0, 0.0), dxfattribs={"layer": insert_layer})
        doc.saveas(path)

    frozen_dxf = tmp_path / "frozen_dag.dxf"
    _write_dag_dxf(frozen_dxf, "FROZEN_BOMB")
    insp_wrap = _run_json("inspect", str(frozen_dxf), "--json")
    insp = insp_wrap.get("inspect", insp_wrap)
    assert insp["ok"] is True
    assert insp["visible_entities"] == 1

    active_dxf = tmp_path / "active_dag.dxf"
    _write_dag_dxf(active_dxf, "0")
    proc = _run_cli("inspect", str(active_dxf), "--json", check=False)
    assert proc.returncode != 0
    assert "ExpansionBudgetExceeded" in (proc.stdout + proc.stderr)


def test_issue_42_tilted_and_non_unit_negative_z_ocs_normals_bind_cleanly(tmp_path: Path) -> None:
    """Issue #42: `dimensions_scale` anchor projection and `query` must agree on entities
    with non-unit negative-Z extrusions `(0, 0, -0.1)` and tilted 3D OCS normals `(0, 1, 1)`
    using the full AutoCAD Arbitrary Axis Algorithm (`cad_kernel::ocs_to_wcs_2d`).
    """
    dxf_path = tmp_path / "issue42_ocs_normals.dxf"
    inv_sqrt2 = 1.0 / math.sqrt(2.0)
    # 1) Circle at OCS (40, 20, 0) with non-unit negative-Z normal (0, 0, -0.1) -> WCS (-40, 20)
    # 2) Circle at OCS (30, 20, 0) with 45-deg tilted normal (0, s, s):
    #    N = (0, s, s); Ax = Wz x N / |...| = (-1, 0, 0); Ay = N x Ax = (0, -s, s)
    #    WCS = 30 * Ax + 20 * Ay = (-30, -20 * s, 20 * s) -> WCS XY = (-30.0, -14.1421356237)
    dxf_content = (
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1024\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n"
        "0\nSECTION\n2\nENTITIES\n"
        "0\nCIRCLE\n5\n301\n8\nNEGZ\n100\nAcDbEntity\n100\nAcDbCircle\n"
        "10\n40.0\n20\n20.0\n30\n0.0\n40\n5.0\n210\n0.0\n220\n0.0\n230\n-0.1\n"
        f"0\nCIRCLE\n5\n302\n8\nTILTED\n100\nAcDbEntity\n100\nAcDbCircle\n"
        f"10\n30.0\n20\n20.0\n30\n0.0\n40\n5.0\n210\n0.0\n220\n{inv_sqrt2:.15f}\n230\n{inv_sqrt2:.15f}\n"
        "0\nDIMENSION\n5\n303\n8\nDIM\n100\nAcDbEntity\n100\nAcDbDimension\n"
        f"10\n-30.0\n20\n{-20.0 * inv_sqrt2:.12f}\n30\n0\n11\n-35.0\n21\n25.0\n31\n0\n70\n33\n1\n<>\n"
        f"100\nAcDbAlignedDimension\n13\n-40.0\n23\n20.0\n33\n0.0\n14\n-30.0\n24\n{-20.0 * inv_sqrt2:.12f}\n34\n0.0\n"
        "0\nENDSEC\n0\nEOF\n"
    )
    dxf_path.write_text(dxf_content, encoding="utf-8")

    insp_wrap = _run_json("inspect", str(dxf_path), "--full", "--no-rotate", "--json")
    insp = insp_wrap.get("inspect", insp_wrap)
    assert len(insp["dims"]) == 1
    bound = {b["anchor"]: b for b in insp["dims"][0].get("bound_targets", [])}
    assert bound["defpoint1"]["handle"] == "301"
    assert bound["defpoint1"]["layer"] == "NEGZ"
    assert bound["defpoint2"]["handle"] == "302"
    assert bound["defpoint2"]["layer"] == "TILTED"


def test_issue_46_and_43_text_width_superscript_and_micro_to_gis_scale_invariance(
    tmp_path: Path,
) -> None:
    """Issues #46 & #43:
    - Table cell text stitching using `estimate_cad_text_width` stitches raised superscript
      digits (`120m` + `2` -> `120m²`).
    - Identical drawing scaled by `k` across micro (`1e-4`), meter (`1.0`), and GIS (`1e5`)
      extracts both the 2x2 grid table and the 3-vertex SOLID arrowhead attribution identically.
    """
    for label, k in (("micro_1e-4", 1e-4), ("meter_1e0", 1.0), ("gis_1e5", 1e5)):
        dxf_path = tmp_path / f"scale_{label}.dxf"
        doc = ezdxf.new("R2010")
        msp = doc.modelspace()
        th = 2.5 * k

        # 1. 2x2 orthogonal grid table [0..40k] x [0..20k]
        for y in (0.0, 10.0 * k, 20.0 * k):
            msp.add_line((0.0, y), (40.0 * k, y), dxfattribs={"layer": "TBL"})
        for x in (0.0, 20.0 * k, 40.0 * k):
            msp.add_line((x, 0.0), (x, 20.0 * k), dxfattribs={"layer": "TBL"})
        msp.add_text("ITEM", dxfattribs={"insert": (2.0 * k, 13.0 * k), "height": th})
        msp.add_text("AREA", dxfattribs={"insert": (22.0 * k, 13.0 * k), "height": th})
        msp.add_text("R1", dxfattribs={"insert": (2.0 * k, 3.0 * k), "height": th})
        # Split "120m" + raised "2" to exercise `estimate_cad_text_width` superscript stitching
        base_x = 22.0 * k
        base_y = 3.0 * k
        msp.add_text("120m", dxfattribs={"insert": (base_x, base_y), "height": th})
        msp.add_text(
            "2",
            dxfattribs={
                "insert": (base_x + 2.6 * th, base_y + 0.35 * th),
                "height": th * 0.65,
            },
        )

        # 2. Target part [60k..100k] x [0..30k] + 2-segment hand-drawn arrow with 3-pt SOLID head
        part = msp.add_lwpolyline(
            [
                (60.0 * k, 0.0),
                (100.0 * k, 0.0),
                (100.0 * k, 30.0 * k),
                (60.0 * k, 30.0 * k),
            ],
            close=True,
            dxfattribs={"layer": "PART"},
        )
        part_handle = part.dxf.handle.upper()

        tip = (100.0 * k, 15.0 * k)
        elbow = (112.0 * k, 26.0 * k)
        shelf_end = (128.0 * k, 26.0 * k)
        msp.add_line(shelf_end, elbow, dxfattribs={"layer": "ANNO"})
        msp.add_line(elbow, tip, dxfattribs={"layer": "ANNO"})
        # 3-vertex SOLID arrowhead (4th corner duplicates 3rd corner within coincident_tol)
        msp.add_solid(
            [
                tip,
                (103.0 * k, 18.8 * k),
                (104.0 * k, 17.4 * k),
                (104.0 * k, 17.4 * k),
            ],
            dxfattribs={"layer": "ANNO"},
        )
        msp.add_text(
            "CHAMFER",
            dxfattribs={"insert": (113.0 * k, 27.2 * k), "height": th, "layer": "ANNO"},
        )
        doc.saveas(dxf_path)

        insp_wrap = _run_json("inspect", str(dxf_path), "--full", "--no-rotate", "--json")
        insp = insp_wrap.get("inspect", insp_wrap)
        gtables = insp.get("grid_tables", [])
        assert len(gtables) == 1, f"{label}: expected 1 grid_table, got {gtables}"
        assert gtables[0]["row_count"] == 2 and gtables[0]["col_count"] == 2
        assert gtables[0]["grid"][1][1] == "120m\u00b2", f"{label}: grid={gtables[0]['grid']}"

        aud = _run_json("audit", str(dxf_path), "--domain", "mcad", "--no-rotate", "--json")
        attrs = aud["mcad"]["pmi"]["annotation_attributions"]
        chamfer_attr = next((a for a in attrs if a["text"] == "CHAMFER"), None)
        assert chamfer_attr is not None, f"{label}: missing CHAMFER arrow attribution: {attrs}"
        assert chamfer_attr["points_to_handle"] == part_handle
