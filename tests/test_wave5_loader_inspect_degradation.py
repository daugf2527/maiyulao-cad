"""Wave 5 Stream 1 CLI regression tests for loader, preflight, R14 indirection,
silent degradation reporting, and cross-verb coordinate precision (#22, #26, #27, #35, #41).
"""
from __future__ import annotations

import json
import os
import subprocess
import time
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
    timeout: float = 15.0,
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


def _run_json(*args: str, timeout: float = 15.0, env: dict[str, str] | None = None) -> dict:
    proc = _run_cli(*args, check=True, timeout=timeout, env=env)
    return json.loads(proc.stdout)


def _build_branching_dag_dxf(depth: int, fanout: int, leaf_self_cycle: bool = False) -> str:
    parts = [
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n",
        "0\nSECTION\n2\nBLOCKS\n",
    ]
    if leaf_self_cycle:
        parts.append(
            "0\nBLOCK\n8\n0\n2\nCYC\n70\n0\n10\n0\n20\n0\n30\n0\n3\nCYC\n1\n\n"
            "0\nINSERT\n8\n0\n2\nCYC\n10\n0\n20\n0\n30\n0\n"
            "0\nENDBLK\n8\n0\n"
        )
    parts.append(
        "0\nBLOCK\n8\n0\n2\nL0\n70\n0\n10\n0\n20\n0\n30\n0\n3\nL0\n1\n\n"
        "0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n1\n21\n0\n31\n0\n"
        + ("0\nINSERT\n8\n0\n2\nCYC\n10\n0\n20\n0\n30\n0\n" if leaf_self_cycle else "")
        + "0\nENDBLK\n8\n0\n"
    )
    for i in range(1, depth + 1):
        prev = f"L{i - 1}"
        inserts = "".join(
            f"0\nINSERT\n8\n0\n2\n{prev}\n10\n{k * 2}\n20\n0\n30\n0\n"
            for k in range(fanout)
        )
        parts.append(
            f"0\nBLOCK\n8\n0\n2\nL{i}\n70\n0\n10\n0\n20\n0\n30\n0\n3\nL{i}\n1\n\n"
            f"{inserts}0\nENDBLK\n8\n0\n"
        )
    parts.append(
        "0\nENDSEC\n0\nSECTION\n2\nENTITIES\n"
        f"0\nINSERT\n8\n0\n2\nL{depth}\n10\n0\n20\n0\n30\n0\n"
        "0\nENDSEC\n0\nEOF\n"
    )
    return "".join(parts)


def test_issue_22_deep_branching_block_dag_does_not_hang(tmp_path: Path) -> None:
    """Issue #22: depth-70 fanout-2 block DAG must terminate in <1s under both default
    budget and MAIYULAO_CAD_MAX_EXPANDED=0, while preserving control contracts.
    """
    dag_d70_f2 = tmp_path / "neg_dag_d70_f2.dxf"
    dag_d70_f2.write_text(_build_branching_dag_dxf(70, 2), encoding="utf-8")

    # 1. Default budget: fast ExpansionBudgetExceeded (< 1s)
    t0 = time.monotonic()
    p_def = _run_cli("inspect", str(dag_d70_f2), "--json", check=False, timeout=5.0)
    elapsed_def = time.monotonic() - t0
    assert elapsed_def < 1.0, f"default inspect took {elapsed_def:.3f}s"
    assert p_def.returncode != 0
    combined_def = p_def.stdout + p_def.stderr
    assert "ExpansionBudgetExceeded" in combined_def

    # 2. MAIYULAO_CAD_MAX_EXPANDED=0: estimator & downstream memory guard still return in < 1s
    t1 = time.monotonic()
    p_zero = _run_cli(
        "inspect",
        str(dag_d70_f2),
        "--json",
        check=False,
        timeout=5.0,
        env={"MAIYULAO_CAD_MAX_EXPANDED": "0"},
    )
    elapsed_zero = time.monotonic() - t1
    assert elapsed_zero < 1.0, f"MAIYULAO_CAD_MAX_EXPANDED=0 inspect took {elapsed_zero:.3f}s"
    assert p_zero.returncode != 0 or p_zero.stdout.strip().startswith("{")

    # 3. Variant with self-cycle attached at leaf also memoizes cleanly in < 1s
    dag_cyc = tmp_path / "neg_dag_d70_f2_cyc.dxf"
    dag_cyc.write_text(_build_branching_dag_dxf(70, 2, leaf_self_cycle=True), encoding="utf-8")
    t_cyc = time.monotonic()
    p_cyc = _run_cli("inspect", str(dag_cyc), "--json", check=False, timeout=5.0)
    assert (time.monotonic() - t_cyc) < 1.0
    assert p_cyc.returncode != 0 and "ExpansionBudgetExceeded" in (p_cyc.stdout + p_cyc.stderr)

    # 4. Control A: depth 70, fanout 1 completes cleanly with depth truncation
    dag_d70_f1 = tmp_path / "ctrl_dag_d70_f1.dxf"
    dag_d70_f1.write_text(_build_branching_dag_dxf(70, 1), encoding="utf-8")
    out_ctrl1 = _run_json("inspect", str(dag_d70_f1), "--json", timeout=5.0)
    insp1 = out_ctrl1.get("inspect", out_ctrl1)
    assert insp1["ok"] is True
    assert insp1["degraded"] is True
    assert insp1["depth_truncated_count"] >= 1
    assert any("block_depth_truncated" in r for r in insp1.get("degraded_reasons") or [])

    # 5. Control B: depth 24 and depth 40, fanout 2 trigger ExpansionBudgetExceeded
    for depth in (24, 40):
        p_ctrl = tmp_path / f"ctrl_dag_d{depth}_f2.dxf"
        p_ctrl.write_text(_build_branching_dag_dxf(depth, 2), encoding="utf-8")
        proc = _run_cli("inspect", str(p_ctrl), "--json", check=False, timeout=5.0)
        assert proc.returncode != 0
        assert "ExpansionBudgetExceeded" in (proc.stdout + proc.stderr)


def test_issue_26_binary_dxf_enforces_512mib_preflight_size_cap(tmp_path: Path) -> None:
    """Issue #26: Oversized (>512 MiB) Binary DXF must be rejected immediately by the
    DXF preflight size cap rather than bypassing preflight via early Ok(false).
    """
    sparse_bin = tmp_path / "oversized_binary.dxf"
    with sparse_bin.open("wb") as fh:
        fh.write(b"AutoCAD Binary DXF\r\n\x1a\x00")
        fh.truncate(512 * 1024 * 1024 + 4096)

    t0 = time.monotonic()
    proc = _run_cli("inspect", str(sparse_bin), "--json", check=False, timeout=5.0)
    elapsed = time.monotonic() - t0
    assert elapsed < 1.0, f"binary DXF preflight took {elapsed:.3f}s"
    assert proc.returncode != 0
    combined = proc.stdout + proc.stderr
    assert "ResourceLimitExceeded" in combined
    assert "DXF file size" in combined


def test_issue_27_r14_dynamic_block_owner_indirection_and_unresolved_fallback(
    tmp_path: Path,
) -> None:
    """Issue #27: R14 DXF whose entities carry `330 1F` pointing to BLOCK_RECORD `*U`
    with XDATA `1001 ACDBDYNAMICBLOCKTRUENAME2 / 1000 *MODEL_SPACE` must recover all
    entities cleanly; truly unresolvable `*U` records must report `degraded: true` and
    `unresolved_block_records(n)`.
    """
    r14_dxf = tmp_path / "synthetic_r14_dyn_indirection.dxf"
    r14_content = (
        "0\nSECTION\n2\nHEADER\n"
        "9\n$ACADVER\n1\nAC1014\n"
        "9\n$INSUNITS\n70\n4\n"
        "0\nENDSEC\n"
        "0\nSECTION\n2\nTABLES\n"
        "0\nTABLE\n2\nSTYLE\n5\n3\n100\nAcDbSymbolTable\n70\n1\n"
        "0\nSTYLE\n5\n11\n100\nAcDbSymbolTableRecord\n100\nAcDbTextStyleTableRecord\n"
        "2\nStandard\n70\n0\n40\n0.0\n41\n1.0\n50\n0.0\n71\n0\n42\n2.5\n3\narial.ttf\n4\n\n"
        "0\nENDTAB\n"
        "0\nTABLE\n2\nBLOCK_RECORD\n5\n1\n100\nAcDbSymbolTable\n70\n2\n"
        "0\nBLOCK_RECORD\n5\n1B\n100\nAcDbSymbolTableRecord\n100\nAcDbBlockTableRecord\n2\n*U\n"
        "1001\nACDBDYNAMICBLOCKTRUENAME2\n1000\n*PAPER_SPACE\n"
        "0\nBLOCK_RECORD\n5\n1F\n100\nAcDbSymbolTableRecord\n100\nAcDbBlockTableRecord\n2\n*U\n"
        "1001\nACDBDYNAMICBLOCKTRUENAME2\n1000\n*MODEL_SPACE\n"
        "0\nENDTAB\n"
        "0\nENDSEC\n"
        "0\nSECTION\n2\nBLOCKS\n"
        "0\nBLOCK\n5\n20\n330\n1F\n100\nAcDbEntity\n8\n0\n100\nAcDbBlockBegin\n2\n*U\n70\n0\n10\n0\n20\n0\n30\n0\n3\n*U\n1\n\n"
        "0\nENDBLK\n5\n21\n330\n1F\n100\nAcDbEntity\n8\n0\n100\nAcDbBlockEnd\n"
        "0\nENDSEC\n"
        "0\nSECTION\n2\nENTITIES\n"
        "0\nLINE\n5\n101\n330\n1F\n100\nAcDbEntity\n8\n0\n100\nAcDbLine\n10\n0\n20\n0\n30\n0\n11\n100\n21\n0\n31\n0\n"
        "0\nLINE\n5\n102\n330\n1F\n100\nAcDbEntity\n8\n0\n100\nAcDbLine\n10\n100\n20\n0\n30\n0\n11\n100\n21\n50\n31\n0\n"
        "0\nCIRCLE\n5\n103\n330\n1F\n100\nAcDbEntity\n8\n0\n100\nAcDbCircle\n10\n50\n20\n25\n30\n0\n40\n10\n"
        "0\nTEXT\n5\n104\n330\n1F\n100\nAcDbEntity\n8\n0\n100\nAcDbText\n10\n10\n20\n10\n30\n0\n40\n5\n1\nR14_RECOVERED\n100\nAcDbText\n"
        "0\nLINE\n5\n201\n330\n1B\n100\nAcDbEntity\n67\n1\n8\n0\n100\nAcDbLine\n10\n0\n20\n0\n30\n0\n11\n210\n21\n297\n31\n0\n"
        "0\nENDSEC\n0\nEOF\n"
    )
    r14_dxf.write_text(r14_content, encoding="utf-8")

    ez_doc = ezdxf.readfile(str(r14_dxf))
    assert len(list(ez_doc.modelspace())) == 4

    out_insp = _run_json("inspect", str(r14_dxf), "--layout", "Model", "--json")
    insp = out_insp.get("inspect", out_insp)
    assert insp["ok"] is True
    assert insp["degraded"] is False, f"unexpected degradation: {insp.get('degraded_reasons')}"
    assert insp["visible_entities"] == 4
    assert any(t["text"] == "R14_RECOVERED" for t in insp.get("texts", []))

    out_q = _run_json("query", str(r14_dxf), "--layout", "Model", "--json")
    assert out_q["ok"] is True
    assert out_q["degraded"] is False
    assert out_q["total"] == 4

    # Negative case: `*U` record has no ACDBDYNAMICBLOCKTRUENAME2 XDATA so space entities
    # cannot be disambiguated -> must surface `degraded=True` and `unresolved_block_records(2)`.
    unresolved_dxf = tmp_path / "synthetic_r14_unresolved_u.dxf"
    unresolved_dxf.write_text(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1014\n0\nENDSEC\n"
        "0\nSECTION\n2\nTABLES\n"
        "0\nTABLE\n2\nBLOCK_RECORD\n5\n1\n100\nAcDbSymbolTable\n70\n1\n"
        "0\nBLOCK_RECORD\n5\n1F\n100\nAcDbSymbolTableRecord\n100\nAcDbBlockTableRecord\n2\n*U\n"
        "0\nENDTAB\n0\nENDSEC\n"
        "0\nSECTION\n2\nENTITIES\n"
        "0\nLINE\n5\n101\n330\n1F\n100\nAcDbEntity\n8\n0\n100\nAcDbLine\n10\n0\n20\n0\n30\n0\n11\n10\n21\n0\n31\n0\n"
        "0\nCIRCLE\n5\n102\n330\n1F\n100\nAcDbEntity\n8\n0\n100\nAcDbCircle\n10\n5\n20\n5\n30\n0\n40\n2\n"
        "0\nENDSEC\n0\nEOF\n",
        encoding="utf-8",
    )
    bad_insp_wrap = _run_json("inspect", str(unresolved_dxf), "--json")
    bad_insp = bad_insp_wrap.get("inspect", bad_insp_wrap)
    assert bad_insp["degraded"] is True
    assert "unresolved_block_records(2)" in (bad_insp.get("degraded_reasons") or [])
    assert bad_insp.get("warning_counts", {}).get("unresolved_block_records") == 2

    bad_q = _run_json("query", str(unresolved_dxf), "--json")
    assert bad_q["degraded"] is True
    assert "unresolved_block_records(2)" in (bad_q.get("degraded_reasons") or [])


def test_issue_35_zero_radius_conics_and_missing_xrefs_surface_degraded_reasons(
    tmp_path: Path,
) -> None:
    """Issue #35:
    1. Zero/negative-radius circles & arcs dropped during projection emit
       `degenerate_entities_dropped(n)` and `degraded: true` in both `inspect` and `query`.
    2. Missing XREF files emit `missing_xrefs(n)` and `degraded: true` in `inspect`.
    """
    # 1. Zero-radius circle + zero-radius arc only
    degen_only = tmp_path / "zero_radius_only.dxf"
    degen_only.write_text(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n"
        "0\nSECTION\n2\nENTITIES\n"
        "0\nCIRCLE\n5\nC1\n8\n0\n10\n10\n20\n20\n30\n0\n40\n0.0\n"
        "0\nARC\n5\nC2\n8\n0\n10\n15\n20\n25\n30\n0\n40\n0.0\n50\n0\n51\n180\n"
        "0\nENDSEC\n0\nEOF\n",
        encoding="utf-8",
    )
    q_deg = _run_json("query", str(degen_only), "--json")
    assert q_deg["total"] == 0
    assert q_deg["degraded"] is True
    assert "degenerate_entities_dropped(2)" in (q_deg.get("degraded_reasons") or [])

    insp_deg_wrap = _run_json("inspect", str(degen_only), "--json")
    insp_deg = insp_deg_wrap.get("inspect", insp_deg_wrap)
    assert insp_deg["degraded"] is True
    assert "degenerate_entities_dropped(2)" in (insp_deg.get("degraded_reasons") or [])
    assert insp_deg.get("warning_counts", {}).get("degenerate_entities_dropped") == 2

    # 2. Missing XREF file -> inspect summary level must be degraded with missing_xrefs(1)
    host_xref = tmp_path / "host_missing_xref.dxf"
    xref_target = tmp_path / "missing_wing.dxf"
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    doc.modelspace().add_line((0, 0), (100, 0))
    doc.add_xref_def(filename="missing_wing.dxf", name="WING_XREF")
    doc.modelspace().add_blockref("WING_XREF", (0, 0))
    doc.saveas(host_xref)

    insp_xr_wrap = _run_json("inspect", str(host_xref), "--json")
    insp_xr = insp_xr_wrap.get("inspect", insp_xr_wrap)
    assert insp_xr["degraded"] is True
    assert "missing_xrefs(1)" in (insp_xr.get("degraded_reasons") or [])
    assert insp_xr.get("warning_counts", {}).get("missing_xrefs") == 1

    # Once the referenced XREF file is present on disk, missing_xrefs clears
    xdoc = ezdxf.new("R2010")
    xdoc.header["$INSUNITS"] = 4
    xdoc.modelspace().add_line((0, 50), (100, 50))
    xdoc.saveas(xref_target)

    insp_ok_wrap = _run_json("inspect", str(host_xref), "--json")
    insp_ok = insp_ok_wrap.get("inspect", insp_ok_wrap)
    assert not any("missing_xrefs" in r for r in (insp_ok.get("degraded_reasons") or []))


def test_issue_1225_zero_sweep_arc_and_ellipse_surface_degenerate_dropped(
    tmp_path: Path,
) -> None:
    """Issue #1225: an ARC/ELLIPSE with a valid radius/axis but equal start/end parameters
    has no sweep and is dropped by projection; inspect/query/measure must all report
    `degenerate_entities_dropped(2)` instead of silently losing it. Representable arcs
    (full turn, tiny sweep) must stay materialized and non-degraded.
    """
    hdr = (
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n"
        "0\nSECTION\n2\nENTITIES\n"
        "0\nLINE\n5\nA0\n8\nW\n10\n0\n20\n0\n30\n0\n11\n100\n21\n0\n31\n0\n"
    )
    ellipse = (
        "0\nELLIPSE\n5\n{h}\n8\nW\n100\nAcDbEntity\n100\nAcDbEllipse\n"
        "10\n0\n20\n0\n30\n0\n11\n20\n21\n0\n31\n0\n40\n0.5\n41\n{s}\n42\n{e}\n"
    )
    end = "0\nENDSEC\n0\nEOF\n"

    zero_sweep = tmp_path / "zero_sweep_conics.dxf"
    zero_sweep.write_text(
        hdr
        + "0\nARC\n5\nA1\n8\nW\n10\n50\n20\n50\n30\n0\n40\n10\n50\n30\n51\n30\n"
        + ellipse.format(h="A2", s="1.0", e="1.0")
        + end,
        encoding="utf-8",
    )
    insp_wrap = _run_json("inspect", str(zero_sweep), "--json")
    insp = insp_wrap.get("inspect", insp_wrap)
    assert insp["degraded"] is True
    assert "degenerate_entities_dropped(2)" in (insp.get("degraded_reasons") or [])
    assert insp.get("warning_counts", {}).get("degenerate_entities_dropped") == 2

    q = _run_json("query", str(zero_sweep), "--json")
    assert q["total"] == 1
    assert q["degraded"] is True
    assert "degenerate_entities_dropped(2)" in (q.get("degraded_reasons") or [])

    m_wrap = _run_json("measure", str(zero_sweep), "--json")
    m = m_wrap.get("measure", m_wrap)
    assert m["degraded"] is True
    assert "degenerate_entities_dropped(2)" in (m.get("degraded_reasons") or [])

    # Negative control: full-turn ARC, tiny nonzero sweep ARC, full and partial ELLIPSE
    # are representable and must neither be dropped nor flagged.
    valid = tmp_path / "valid_sweep_conics.dxf"
    valid.write_text(
        hdr
        + "0\nARC\n5\nB1\n8\nW\n10\n0\n20\n0\n30\n0\n40\n5\n50\n0\n51\n360\n"
        + "0\nARC\n5\nB2\n8\nW\n10\n0\n20\n0\n30\n0\n40\n5\n50\n30\n51\n30.001\n"
        + ellipse.format(h="B3", s="0.0", e="6.283185307179586")
        + ellipse.format(h="B4", s="1.0", e="2.0")
        + end,
        encoding="utf-8",
    )
    q_ok = _run_json("query", str(valid), "--json")
    assert q_ok["total"] == 5
    assert not any(
        "degenerate_entities_dropped" in r for r in (q_ok.get("degraded_reasons") or [])
    )
    insp_ok_wrap = _run_json("inspect", str(valid), "--json")
    insp_ok = insp_ok_wrap.get("inspect", insp_ok_wrap)
    assert not any(
        "degenerate_entities_dropped" in r for r in (insp_ok.get("degraded_reasons") or [])
    )


def test_issue_41_inspect_and_query_preserve_full_f64_precision_across_scales(
    tmp_path: Path,
) -> None:
    """Issue #41: `inspect` text coordinates/heights and table/title-block bboxes must
    preserve full finite f64 precision without 2-decimal rounding, matching `query`.
    """
    for suffix, insunits, tx, ty, th in (
        ("standard", 4, 1.23456789, 9.87654321, 2.3456789),
        ("sub_mm_meters", 6, 0.00123456789, 0.00987654321, 0.00234567),
    ):
        dxf_path = tmp_path / f"precision_{suffix}.dxf"
        doc = ezdxf.new("R2010")
        doc.header["$INSUNITS"] = insunits
        msp = doc.modelspace()
        msp.add_text(
            "PRECISION_PROBE",
            dxfattribs={"insert": (tx, ty), "height": th},
        )
        msp.add_mtext(
            "MTEXT_PROBE",
            dxfattribs={"insert": (tx * 3.0, ty * 2.0), "char_height": th * 1.5},
        )
        blk = doc.blocks.new("PREC_BLK")
        blk.add_text(
            "NESTED_PROBE",
            dxfattribs={"insert": (tx * 0.5, ty * 0.25), "height": th},
        )
        msp.add_blockref("PREC_BLK", (tx * 10.0, ty * 10.0))
        doc.saveas(dxf_path)

        insp_wrap = _run_json("inspect", str(dxf_path), "--full", "--no-rotate", "--json")
        insp = insp_wrap.get("inspect", insp_wrap)
        q_txt = _run_json(
            "query", str(dxf_path), "--type", "ANY_TEXT", "--no-rotate", "--include-points", "--json"
        )

        assert len(insp["texts"]) == q_txt["total"] == 3
        insp_by_text = {t["text"]: t for t in insp["texts"]}
        assert insp_by_text["PRECISION_PROBE"]["x"] == pytest.approx(tx, abs=1e-12)
        assert insp_by_text["PRECISION_PROBE"]["y"] == pytest.approx(ty, abs=1e-12)
        assert insp_by_text["PRECISION_PROBE"]["height"] == pytest.approx(th, abs=1e-12)

        for it, qt in zip(insp["texts"], q_txt["entities"]):
            assert it["text"] == qt["text"]
            qx, qy = qt["points"][0]
            assert it["x"] == pytest.approx(qx, abs=1e-12)
            assert it["y"] == pytest.approx(qy, abs=1e-12)
            assert it["height"] == pytest.approx(qt["height"], abs=1e-12)

        png_out = tmp_path / f"precision_{suffix}.png"
        rend = _run_json("render", str(dxf_path), "-o", str(png_out), "--no-rotate", "--json")
        ib = insp["bbox"]
        assert [ib["xmin"], ib["ymin"], ib["xmax"], ib["ymax"]] == rend["bbox"]
