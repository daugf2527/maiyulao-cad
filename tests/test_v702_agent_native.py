"""v7.0.2 Agent-Native CLI tests (TDD):
- Fix #1: inspect --json compact summary mode, --fields, --full, --include-entities, --max-texts
- Fix #2: structured JSON error envelope when --json is passed
- Fix #3: `maiyulao-cad schema [command]` introspection + `skills/maiyulao-cad/SKILL.md`
- Fix #4: per-tile label index `tiles_index` in `tilemap.json`
"""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")

ROOT = Path(__file__).resolve().parents[1]
BIN = Path(
    os.environ.get("MAIYULAO_CAD_BIN")
    or os.environ.get("CAD_BIN")
    or os.environ.get("CADPEEK_CLI_BIN")
    or str(ROOT / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad")
)
SKILL_MD = ROOT / "skills" / "maiyulao-cad" / "SKILL.md"


def _make_dense_dxf(path: Path, n_texts: int = 220, n_lines: int = 260) -> None:
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for i in range(n_lines):
        y = float(i * 10)
        msp.add_line((0.0, y), (500.0, y))
    for i in range(n_texts):
        msp.add_text(
            f"LABEL_{i:03d}_C30",
            dxfattribs={"insert": (float((i % 10) * 50), float((i // 10) * 20)), "height": 5.0},
        )
    doc.saveas(str(path))


def test_fix1_inspect_summary_mode_and_projection(tmp_path: Path):
    assert BIN.exists(), f"Binary missing: {BIN}"
    dxf = tmp_path / "dense.dxf"
    _make_dense_dxf(dxf)

    # Default --json: compact summary_mode
    res = subprocess.run([str(BIN), "inspect", str(dxf), "--json"], capture_output=True, text=True, check=True)
    data = json.loads(res.stdout)
    ins = data["inspect"]
    assert ins["summary_mode"] is True
    assert ins["entity_rows_omitted"] is True
    assert "entity_rows" not in ins
    assert "text_rows" not in ins
    assert ins["entity_rows_total"] >= 480
    assert ins["texts_total"] == 220
    assert ins["texts_truncated"] is True
    assert len(ins["texts"]) == 80
    assert "cad_query" in ins["hint"]

    # --max-texts 15
    res_15 = subprocess.run(
        [str(BIN), "inspect", str(dxf), "--max-texts", "15", "--json"],
        capture_output=True,
        text=True,
        check=True,
    )
    ins_15 = json.loads(res_15.stdout)["inspect"]
    assert len(ins_15["texts"]) == 15
    assert ins_15["texts_truncated"] is True

    # --include-entities
    res_ent = subprocess.run(
        [str(BIN), "inspect", str(dxf), "--include-entities", "--json"],
        capture_output=True,
        text=True,
        check=True,
    )
    ins_ent = json.loads(res_ent.stdout)["inspect"]
    assert ins_ent["entity_rows_omitted"] is False
    assert len(ins_ent["entity_rows"]) >= 480

    # --full (entity_rows still omitted unless --include-entities is explicitly passed)
    res_full = subprocess.run(
        [str(BIN), "inspect", str(dxf), "--full", "--json"],
        capture_output=True,
        text=True,
        check=True,
    )
    ins_full = json.loads(res_full.stdout)["inspect"]
    assert len(ins_full["texts"]) == 220
    assert ins_full["entity_rows_omitted"] is True
    assert "entity_rows" not in ins_full
    assert "text_rows" not in ins_full

    # --fields projection
    res_fields = subprocess.run(
        [str(BIN), "inspect", str(dxf), "--fields", "bbox,needs_oda_fallback", "--json"],
        capture_output=True,
        text=True,
        check=True,
    )
    ins_fields = json.loads(res_fields.stdout)["inspect"]
    assert {"bbox", "needs_oda_fallback"}.issubset(ins_fields.keys())
    # --fields always keeps the document identity, right after ok
    keys = list(ins_fields)
    assert "doc_id" in ins_fields and keys.index("doc_id") == keys.index("ok") + 1
    assert all(
        k in {"bbox", "needs_oda_fallback", "ok", "doc_id"} or k.endswith(("_total", "_truncated"))
        for k in ins_fields.keys()
    )
    assert "texts" not in ins_fields and "entity_rows" not in ins_fields


def test_fix2_structured_json_error_envelope(tmp_path: Path):
    # FILE_NOT_FOUND
    res = subprocess.run(
        [str(BIN), "inspect", str(tmp_path / "missing_file.dwg"), "--json"],
        capture_output=True,
        text=True,
    )
    assert res.returncode == 1
    err = json.loads(res.stdout)
    assert err["ok"] is False
    assert err["error_code"] == "FILE_NOT_FOUND"
    assert err["hint"]
    assert res.stderr.strip()

    # INVALID_BBOX (CLI usage error -> exit code 2)
    dxf = tmp_path / "ok.dxf"
    _make_dense_dxf(dxf, n_texts=2, n_lines=4)
    res_bb = subprocess.run(
        [str(BIN), "crop", str(dxf), "-o", str(tmp_path / "out.jpg"), "--bbox", "bad,coords", "--json"],
        capture_output=True,
        text=True,
    )
    assert res_bb.returncode == 2
    err_bb = json.loads(res_bb.stdout)
    assert err_bb["ok"] is False
    assert err_bb["error_code"] == "INVALID_BBOX"
    assert "--bbox" in err_bb["hint"]

    # EMPTY_DRAWING
    empty = tmp_path / "empty.dwg"
    empty.write_bytes(b"")
    res_em = subprocess.run(
        [str(BIN), "inspect", str(empty), "--json"],
        capture_output=True,
        text=True,
    )
    assert res_em.returncode == 1
    err_em = json.loads(res_em.stdout)
    assert err_em["ok"] is False
    assert err_em["error_code"] == "EMPTY_DRAWING"

    # UNSUPPORTED_FORMAT
    bad_ext = tmp_path / "notes.txt"
    bad_ext.write_text("hello", encoding="utf-8")
    res_fmt = subprocess.run(
        [str(BIN), "inspect", str(bad_ext), "--json"],
        capture_output=True,
        text=True,
    )
    assert res_fmt.returncode == 1
    err_fmt = json.loads(res_fmt.stdout)
    assert err_fmt["ok"] is False
    assert err_fmt["error_code"] == "UNSUPPORTED_FORMAT"


def test_fix3_schema_and_skill_file():
    res = subprocess.run([str(BIN), "schema"], capture_output=True, text=True, check=True)
    top = json.loads(res.stdout)
    assert top["ok"] is True
    semver = tuple(int(x) for x in top["version"].split("-")[0].split("."))
    assert semver >= (7, 0, 2)
    names = {c["name"] for c in top["commands"]}
    assert {
        "inspect", "query", "measure", "render", "audit", "diff", "annotate",
        "doctor", "schema", "mcp",
    }.issubset(names)
    aliases = set(top.get("legacy_aliases", []))
    assert {
        "search", "crop", "pdf", "svg", "tile",
        "frames", "stats", "loops", "health", "batch", "catalog-search",
    }.issubset(aliases)
    assert top["agent_invariants"]
    assert top["exit_codes"]["0"]

    res_crop = subprocess.run([str(BIN), "schema", "crop"], capture_output=True, text=True, check=True)
    crop_s = json.loads(res_crop.stdout)
    assert crop_s["ok"] is True
    assert crop_s["command"] == "crop"
    flag_names = {f["name"] for f in crop_s["flags"]}
    assert {"--out", "--bbox", "--norm", "--theme", "--max-px", "--max-kb", "--split-frames", "--json"}.issubset(flag_names)
    assert crop_s["json_output_keys"]
    assert crop_s["examples"]

    assert SKILL_MD.exists(), f"Missing skill file: {SKILL_MD}"
    txt = SKILL_MD.read_text(encoding="utf-8")
    assert txt.startswith("---\n")
    assert "name: maiyulao-cad" in txt
    assert "/home/" not in txt


def test_fix4_per_tile_label_index(tmp_path: Path):
    dxf = tmp_path / "labelled_map.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    # Frame spanning [0..1000] x [0..1000]
    msp.add_lwpolyline([(0, 0), (1000, 0), (1000, 1000), (0, 1000)], close=True)
    msp.add_text("NW_STATION", dxfattribs={"insert": (150, 850), "height": 20})
    msp.add_text("SE_PLANT", dxfattribs={"insert": (850, 150), "height": 20})
    doc.saveas(str(dxf))

    out_dir = tmp_path / "tiles_out"
    res = subprocess.run(
        [str(BIN), "tile", str(dxf), "-o", str(out_dir), "--min-zoom", "1", "--max-zoom", "1", "--json"],
        capture_output=True,
        text=True,
        check=True,
    )
    meta = json.loads(res.stdout)
    assert meta["ok"] is True
    assert meta["indexed_labels"] >= 2

    tilemap = json.loads((out_dir / "tilemap.json").read_text(encoding="utf-8"))
    t_idx = tilemap["tiles_index"]
    assert len(t_idx) >= 2
    by_xy = {(it["x"], it["y"]): it for it in t_idx}
    # z=1 local_deepzoom: x=0,y=0 is NW; x=1,y=1 is SE
    assert "NW_STATION" in by_xy[(0, 0)]["labels"]
    assert "SE_PLANT" not in by_xy[(0, 0)]["labels"]
    assert "SE_PLANT" in by_xy[(1, 1)]["labels"]
    assert "NW_STATION" not in by_xy[(1, 1)]["labels"]
