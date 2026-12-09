#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Tests for v9.0 M1 Step 0: torture_master.dxf fixture & golden_parity_gate.py."""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
from pathlib import Path

import ezdxf
import numpy as np
import pytest
from PIL import Image

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPTS_DIR = REPO_ROOT / "scripts"
FIXTURE_DXF = REPO_ROOT / "tests" / "fixtures" / "torture_master.dxf"
GENERATOR_PY = SCRIPTS_DIR / "make_torture_master.py"
GATE_PY = SCRIPTS_DIR / "golden_parity_gate.py"
CAD_BIN = Path(
    shutil.which("maiyulao-cad")
    or str(Path.home() / ".local" / "bin" / "maiyulao-cad")
)

if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import golden_parity_gate as gate  # noqa: E402
import make_torture_master as gen  # noqa: E402


def test_torture_master_fixture_covers_all_required_features(tmp_path: Path):
    """Verify torture_master.dxf reproduces cleanly and contains every required CAD feature."""
    assert FIXTURE_DXF.is_file(), f"Missing fixture: {FIXTURE_DXF}"

    # Verify generator script produces a valid identical-schema DXF cleanly
    regen = tmp_path / "regen_torture_master.dxf"
    gen.build_torture_master(regen)
    assert regen.is_file() and regen.stat().st_size > 20000

    raw_text = FIXTURE_DXF.read_text(encoding="utf-8", errors="ignore")
    # Ensure no private local home paths leaked into fixture
    assert str(Path.home()) not in raw_text
    assert "ACAD_SORTENTS" in raw_text
    assert "SORTENTSTABLE" in raw_text

    doc = ezdxf.readfile(str(FIXTURE_DXF))
    required_layers = {
        "A-WALL",
        "A-DOOR",
        "A-TEXT",
        "A-HATCH",
        "A-GAS",
        "A-DIM",
        "A-3D",
        "A-DEFPOINTS",
        "A-FROZEN",
    }
    assert required_layers.issubset({ly.dxf.name for ly in doc.layers})
    assert doc.layers.get("A-FROZEN").is_frozen()

    # Complex text-embedded linetype GAS_LINE
    assert "GAS_LINE" in doc.linetypes
    lt = doc.linetypes.get("GAS_LINE")
    assert any("GAS" in str(tag) for tag in lt.pattern_tags.tags)

    msp = doc.modelspace()
    etypes = {e.dxftype() for e in msp}
    for req_type in (
        "HATCH",
        "TEXT",
        "MTEXT",
        "LINE",
        "LWPOLYLINE",
        "ELLIPSE",
        "SPLINE",
        "INSERT",
        "SOLID",
        "WIPEOUT",
        "DIMENSION",
    ):
        assert req_type in etypes, f"Missing entity type {req_type}"

    # Bulge + variable start/end widths
    lwps = [e for e in msp if e.dxftype() == "LWPOLYLINE"]
    assert any(any(abs(pt[4]) > 0.1 for pt in lp.get_points("xyseb")) for lp in lwps)
    assert any(any(pt[2] > 1.0 or pt[3] > 1.0 for pt in lp.get_points("xyseb")) for lp in lwps)

    # Mirrored ELLIPSE extrusion=(0, 0, -1)
    ellipses = [e for e in msp if e.dxftype() == "ELLIPSE"]
    assert any(tuple(round(v, 3) for v in el.dxf.extrusion) == (0.0, 0.0, -1.0) for el in ellipses)

    # Nested BLK_EQUIP, xscale=-1 mirror, MINSERT 2x3, ATTRIB
    inserts = [e for e in msp if e.dxftype() == "INSERT"]
    equip_inserts = [ins for ins in inserts if ins.dxf.name == "BLK_EQUIP"]
    assert len(equip_inserts) == 3
    assert any(ins.dxf.xscale < 0 for ins in equip_inserts)
    assert any(ins.dxf.row_count == 2 and ins.dxf.column_count == 3 for ins in equip_inserts)
    assert any(len(ins.attribs) >= 1 for ins in equip_inserts)

    # Polygonal XCLIP on BLK_CLIP_GRID
    from ezdxf.xclip import XClip

    clip_inserts = [ins for ins in inserts if ins.dxf.name == "BLK_CLIP_GRID"]
    assert len(clip_inserts) == 1
    xc = XClip(clip_inserts[0])
    assert xc.has_clipping_path
    assert len(xc.get_wcs_clipping_path().vertices) >= 5

    # DIMENSIONs: both with *D block and deliberately stripped *D block
    dims = [e for e in msp if e.dxftype() == "DIMENSION"]
    assert len(dims) == 4
    with_blk = [d for d in dims if d.dxf.get("geometry", "").startswith("*D")]
    without_blk = [d for d in dims if not d.dxf.get("geometry")]
    assert len(with_blk) == 2 and len(without_blk) == 2

    # Layout1 PaperSpace 1:100 viewport with non-rectangular clipping boundary
    psp = doc.layouts.get("Layout1")
    vps = [e for e in psp if e.dxftype() == "VIEWPORT" and e.dxf.id != 1]
    assert len(vps) == 1
    assert vps[0].has_extended_clipping_path
    assert pytest.approx(vps[0].dxf.height / vps[0].dxf.view_height, rel=1e-4) == 0.01


@pytest.mark.skipif(not CAD_BIN.is_file(), reason="maiyulao-cad binary not present")
def test_torture_master_parsed_cleanly_by_maiyulao_cad():
    """Verify maiyulao-cad extracts tables, dims, symbols, and excludes frozen layers."""
    proc = subprocess.run(
        [str(CAD_BIN), "inspect", str(FIXTURE_DXF), "--json"],
        capture_output=True,
        text=True,
        check=True,
    )
    ins = json.loads(proc.stdout)["inspect"]
    assert ins["ok"] is True
    assert ins["dims_total"] == 4
    assert ins["grid_tables_total"] >= 2
    assert ins["title_block"] is not None
    assert ins["title_block"]["drawing_no"] == "TEST-MASTER-001"

    all_text = " ".join(t["text"] for t in ins["texts"])
    assert "FROZEN_LAYER_HIDDEN" not in all_text
    assert "SORTENTS_TEXT_OVER_HATCH" in all_text
    assert "Ø100" in all_text and "45°" in all_text and "±0.5" in all_text


def test_ssim_unit_behavior(tmp_path: Path):
    """Verify pure PIL+numpy windowed SSIM behaves accurately on identical and perturbed images."""
    rng = np.random.default_rng(42)
    base = rng.integers(30, 220, (128, 160), dtype=np.uint8)
    p_base = tmp_path / "base.png"
    p_same = tmp_path / "same.png"
    p_noisy = tmp_path / "noisy.png"
    p_diff_size = tmp_path / "diff_size.png"

    Image.fromarray(base).save(p_base)
    Image.fromarray(base).save(p_same)
    altered = base.copy()
    altered[16:96, 24:120] = 0
    Image.fromarray(altered).save(p_noisy)
    Image.fromarray(base[:64, :80]).save(p_diff_size)

    assert gate.compute_ssim(p_base, p_same) == 1.0
    assert gate.compute_ssim(p_base, p_noisy) < 0.90
    assert gate.compute_ssim(p_base, p_diff_size) == 0.0


@pytest.mark.skipif(not CAD_BIN.is_file(), reason="maiyulao-cad binary not present")
def test_golden_parity_gate_freeze_verify_and_regression_detection(tmp_path: Path):
    """Verify freeze + self-parity verify + visual/structural regression rejection + allow-improved."""
    baseline_dir = tmp_path / "baseline"
    report_ok = tmp_path / "report_ok.json"

    # 1. Freeze torture_master.dxf via CLI
    p_freeze = subprocess.run(
        [
            sys.executable,
            str(GATE_PY),
            "freeze",
            "--bin",
            str(CAD_BIN),
            "--out",
            str(baseline_dir),
            "--files",
            str(FIXTURE_DXF),
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    assert "Frozen 1 drawings" in p_freeze.stdout
    manifest_path = baseline_dir / "manifest.json"
    assert manifest_path.is_file()

    # 2. Verify self-parity -> exit 0, SSIM = 1.0
    p_verify = subprocess.run(
        [
            sys.executable,
            str(GATE_PY),
            "verify",
            "--bin",
            str(CAD_BIN),
            "--baseline",
            str(baseline_dir),
            "--min-ssim",
            "0.990",
            "--report",
            str(report_ok),
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert p_verify.returncode == 0, p_verify.stdout + p_verify.stderr
    rep = json.loads(report_ok.read_text(encoding="utf-8"))
    assert rep["all_passed"] is True
    assert rep["results"][0]["ssim"] == 1.0

    # 3. Simulate visual regression by blacking out half of baseline JPG -> must exit 1
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    jpg_rel = manifest["entries"][0]["crop"]["jpg_rel"]
    jpg_file = baseline_dir / jpg_rel
    with Image.open(jpg_file) as im:
        arr = np.asarray(im.convert("RGB")).copy()
    arr[: arr.shape[0] // 2, :, :] = 0
    Image.fromarray(arr).save(jpg_file)

    p_reg = subprocess.run(
        [
            sys.executable,
            str(GATE_PY),
            "verify",
            "--bin",
            str(CAD_BIN),
            "--baseline",
            str(baseline_dir),
            "--min-ssim",
            "0.990",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert p_reg.returncode == 1
    assert "FAIL" in p_reg.stdout

    # 4. --allow-improved torture_master.dxf must pass visual diff when intentionally improved
    p_allow = subprocess.run(
        [
            sys.executable,
            str(GATE_PY),
            "verify",
            "--bin",
            str(CAD_BIN),
            "--baseline",
            str(baseline_dir),
            "--min-ssim",
            "0.990",
            "--allow-improved",
            "torture_master.dxf",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert p_allow.returncode == 0, p_allow.stdout + p_allow.stderr
    assert "allowed_improved" in p_allow.stdout

    # 5. Structural regression (visible_entities mismatch without allow-improved) must fail
    manifest["entries"][0]["inspect"]["visible_entities"] += 10
    manifest_path.write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    p_struct = subprocess.run(
        [
            sys.executable,
            str(GATE_PY),
            "verify",
            "--bin",
            str(CAD_BIN),
            "--baseline",
            str(baseline_dir),
            "--min-ssim",
            "0.990",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert p_struct.returncode == 1
    assert "inspect.visible_entities" in p_struct.stdout


def test_python_cli_v9_measure_and_render_smoke(tmp_path: Path):
    """Smoke-test Python CLI v9.0 unified measure/render commands with --json."""
    env = dict(**__import__("os").environ)
    env["PYTHONPATH"] = str(REPO_ROOT / "src")

    # 1. measure (default stats mode + --layer + --loops)
    p_ms = subprocess.run(
        [sys.executable, "-m", "cadpeek.cli", "measure", str(FIXTURE_DXF), "--json"],
        capture_output=True,
        text=True,
        env=env,
        check=True,
    )
    ms_data = json.loads(p_ms.stdout)
    assert "summary" in ms_data and ms_data["summary"]["total_visible_entities"] > 0

    p_ms_loops = subprocess.run(
        [sys.executable, "-m", "cadpeek.cli", "measure", str(FIXTURE_DXF), "--loops", "--json"],
        capture_output=True,
        text=True,
        env=env,
        check=True,
    )
    loops_data = json.loads(p_ms_loops.stdout)
    assert "loops" in loops_data

    # 2. render -> .jpg, .pdf, .svg with --json
    for ext in (".jpg", ".pdf", ".svg"):
        out_f = tmp_path / f"out{ext}"
        p_rn = subprocess.run(
            [sys.executable, "-m", "cadpeek.cli", "render", str(FIXTURE_DXF), "-o", str(out_f), "--json"],
            capture_output=True,
            text=True,
            env=env,
            check=True,
        )
        rn_data = json.loads(p_rn.stdout)
        assert rn_data.get("ok") is True, f"render {ext} failed: {rn_data}"
        assert out_f.exists() and out_f.stat().st_size > 100

