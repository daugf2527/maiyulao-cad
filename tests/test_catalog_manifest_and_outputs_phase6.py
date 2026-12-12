"""Phase 6 integration regression tests:
- Catalog 3-file generation_id + XXH3-128 manifest verification preventing cross-process mix
- Multi-backend output parity across PNG, SVG, PDF, and tiles (bbox conservation & valid outputs)
"""
from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest
from PIL import Image

REPO = Path(__file__).resolve().parents[1]
SAMPLE_DWG = REPO / "tests/fixtures/public_dwgs/sample_AC1018.dwg"


def _cli_bin() -> Path:
    for key in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        val = os.environ.get(key)
        if val and Path(val).is_file():
            return Path(val)
    dbg = REPO / "rust/cadpeek_rs/target/debug/maiyulao-cad"
    if dbg.is_file():
        return dbg
    return REPO / "rust/cadpeek_rs/target/release/maiyulao-cad"


def _run_cli(*args: str, timeout: float = 60.0) -> tuple[int, dict | None, str]:
    cp = subprocess.run(
        [str(_cli_bin()), *args],
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    js = None
    try:
        js = json.loads(cp.stdout)
    except Exception:
        pass
    return cp.returncode, js, cp.stderr


def test_catalog_three_file_manifest_integrity_cli(tmp_path: Path) -> None:
    in_dir = tmp_path / "drawings"
    out_dir = tmp_path / "catalog_out"
    in_dir.mkdir()
    doc = ezdxf.new("R2010")
    doc.modelspace().add_text("PHASE6_CLI_MANIFEST_KEY", dxfattribs={"insert": (10.0, 20.0), "height": 5.0})
    doc.saveas(str(in_dir / "a.dxf"))

    rc, cat, err = _run_cli("inspect", str(in_dir), "--out", str(out_dir), "--json")
    assert rc == 0, err
    assert cat is not None and cat.get("ok") is True
    assert cat.get("generation_id")
    manifest = cat.get("manifest")
    assert manifest is not None
    assert manifest["generation_id"] == cat["generation_id"]
    assert manifest["catalog_search_jsonl"]["bytes"] > 0
    assert manifest["catalog_summary_csv"]["bytes"] > 0

    # Healthy catalog search succeeds
    rc_q, jq, err_q = _run_cli("query", str(out_dir), "--text", "PHASE6_CLI_MANIFEST_KEY", "--json")
    assert rc_q == 0, err_q
    assert jq is not None and jq["total_hits"] == 1

    # Equal-length overwrite of catalog_search.jsonl simulates cross-process mix -> rejected
    jsonl_p = out_dir / "catalog_search.jsonl"
    orig_jsonl = jsonl_p.read_bytes()
    jsonl_p.write_bytes(orig_jsonl.replace(b"PHASE6_CLI", b"PHASE9_CLI", 1))
    rc_bad, jbad, err_bad = _run_cli("query", str(out_dir), "--text", "PHASE9_CLI", "--json")
    assert rc_bad != 0
    combined = (json.dumps(jbad) if jbad else "") + err_bad
    assert "CatalogIntegrityError" in combined and "catalog_search.jsonl" in combined
    jsonl_p.write_bytes(orig_jsonl)

    # Tampered catalog_summary.csv also rejected
    csv_p = out_dir / "catalog_summary.csv"
    orig_csv = csv_p.read_bytes()
    csv_p.write_bytes(orig_csv + b"extra_stale_row\r\n")
    rc_bad2, jbad2, err_bad2 = _run_cli("query", str(out_dir), "--text", "PHASE6_CLI_MANIFEST_KEY", "--json")
    assert rc_bad2 != 0
    combined2 = (json.dumps(jbad2) if jbad2 else "") + err_bad2
    assert "CatalogIntegrityError" in combined2 and "catalog_summary.csv" in combined2
    csv_p.write_bytes(orig_csv)

    # Restored catalog passes again
    rc_ok, jok, err_ok = _run_cli("query", str(out_dir), "--text", "PHASE6_CLI_MANIFEST_KEY", "--json")
    assert rc_ok == 0, err_ok
    assert jok is not None and jok["total_hits"] == 1


def test_png_svg_pdf_tiles_bbox_conservation_and_validity(tmp_path: Path) -> None:
    assert SAMPLE_DWG.is_file()
    rc_i, raw_i, err_i = _run_cli("inspect", str(SAMPLE_DWG), "--json")
    assert rc_i == 0, err_i
    ji = raw_i.get("inspect", raw_i)
    ib = ji["bbox"]
    insp_bbox = [ib["xmin"], ib["ymin"], ib["xmax"], ib["ymax"]]

    out_png = tmp_path / "sample.png"
    rc_p, jp, err_p = _run_cli("render", str(SAMPLE_DWG), "-o", str(out_png), "--max-px", "600", "--json")
    assert rc_p == 0, err_p
    assert out_png.is_file()
    with Image.open(out_png) as im:
        assert im.format == "PNG"
        assert im.size[0] > 0 and im.size[1] > 0
    assert jp["bbox"] == pytest.approx(insp_bbox, rel=1e-4, abs=1e-3)

    out_svg = tmp_path / "sample.svg"
    rc_s, js, err_s = _run_cli("render", str(SAMPLE_DWG), "-o", str(out_svg), "--max-px", "600", "--json")
    assert rc_s == 0, err_s
    assert out_svg.is_file() and "<svg" in out_svg.read_text(encoding="utf-8")[:512]
    assert js["bbox"] == pytest.approx(insp_bbox, rel=1e-4, abs=1e-3)

    out_pdf = tmp_path / "sample.pdf"
    rc_f, jf, err_f = _run_cli("render", str(SAMPLE_DWG), "-o", str(out_pdf), "--json")
    assert rc_f == 0, err_f
    assert out_pdf.is_file() and out_pdf.read_bytes().startswith(b"%PDF-")
    assert jf["pages"][0]["bbox"] == pytest.approx(insp_bbox, rel=1e-4, abs=1e-3)

    out_tiles = tmp_path / "tiles_dir"
    rc_t, jt, err_t = _run_cli(
        "render", str(SAMPLE_DWG), "--tiles", "--max-zoom", "1", "-o", str(out_tiles), "--json"
    )
    assert rc_t == 0, err_t
    assert jt is not None and jt.get("ok") is True
    assert jt["tile_count"] >= 1
    assert (out_tiles / "tilemap.json").is_file()
    assert (out_tiles / "index.html").is_file()
    assert any(out_tiles.rglob("*.png"))
