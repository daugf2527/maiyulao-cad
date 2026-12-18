"""Phase 2 writeback fidelity & non-destructive safety gate (CLI, MCP, PyO3).

Covers:
  1. XDATA group code 1005 fidelity on `title_block-iso.dwg`:
     - `.dwg` writeback (default & `--strict-lossless`) preserves `0x54B` verbatim (`degraded=False`).
     - `.dxf` default writeback succeeds with explicit `xdata_dangling_handle_zeroed` diagnostic.
     - `.dxf --strict-lossless` (CLI / MCP / PyO3) refuses with `LOSSY_WRITE_REFUSED` and leaves
       any pre-existing target file byte-for-byte intact with zero leftover temp files.
  2. All 15 public DWGs across DXF, strict DXF, DWG, strict DWG, and second-pass roundtrip:
     - Original file SHA-256 unchanged across every invocation.
     - Honest loss reporting for upstream format limitations (`sample_AC1014`/`AC1015` DWG object
       omission, `new-office-layout-with-xref` DXF unknown-object omission, `title_block-iso`
       DXF dangling 1005 handle zeroing).
  3. Concurrent same-target CLI writes never corrupt output or leave `.cad-review-*` temp files.
"""
from __future__ import annotations

import concurrent.futures
import hashlib
import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest

from cadpeek import _rust_core

REPO_ROOT = Path(__file__).resolve().parents[1]
PUB_DIR = REPO_ROOT / "tests" / "fixtures" / "public_dwgs"


def _cli_bin() -> Path:
    for var in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        val = os.environ.get(var)
        if val:
            return Path(val)
    for rel in (
        "rust/cadpeek_rs/target/debug/maiyulao-cad",
        "rust/cadpeek_rs/target/release/maiyulao-cad",
    ):
        p = REPO_ROOT / rel
        if p.is_file():
            return p
    pytest.skip("maiyulao-cad CLI binary not found")


def _run_cli(*args: str, timeout: int = 60) -> tuple[int, dict | None, str]:
    cp = subprocess.run(
        [str(_cli_bin()), *args],
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    js = None
    if cp.stdout.strip().startswith("{"):
        try:
            js = json.loads(cp.stdout)
        except json.JSONDecodeError:
            js = None
    return cp.returncode, js, cp.stderr


def _sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def test_title_block_iso_xdata_1005_cli_mcp_pyo3_strict_contract(tmp_path: Path) -> None:
    src = PUB_DIR / "title_block-iso.dwg"
    assert src.is_file()
    src_sha = _sha256(src)

    # 1. CLI .dwg --strict-lossless succeeds losslessly (0x54B preserved verbatim)
    out_dwg = tmp_path / "tb_strict.dwg"
    rc, js, err = _run_cli(
        "annotate", str(src), "-o", str(out_dwg),
        "--note", "0,0,CHECK_DWG", "--strict-lossless", "--json",
    )
    assert rc == 0, f"DWG strict failed: {err} {js}"
    assert js is not None and js["ok"] is True and js["degraded"] is False
    assert js["write_warnings"] == []

    # 2. CLI .dxf default succeeds with explicit dangling-handle diagnostic
    out_dxf = tmp_path / "tb_default.dxf"
    rc, js, err = _run_cli(
        "annotate", str(src), "-o", str(out_dxf),
        "--note", "0,0,CHECK_DXF", "--json",
    )
    assert rc == 0, f"DXF default failed: {err} {js}"
    assert js is not None and js["degraded"] is True
    assert any(
        "xdata_dangling_handle_zeroed" in w and "0x54B->0" in w
        for w in js["write_warnings"]
    ), f"unexpected warnings: {js['write_warnings']}"

    # 3. CLI .dxf --strict-lossless refuses with LOSSY_WRITE_REFUSED and preserves existing target
    existing_dxf = tmp_path / "tb_strict.dxf"
    existing_dxf.write_bytes(b"KEEP_ME_INTACT_CLI")
    rc, js, _ = _run_cli(
        "annotate", str(src), "-o", str(existing_dxf),
        "--note", "0,0,CHECK_STRICT", "--strict-lossless", "--json",
    )
    assert rc != 0
    assert js is not None and js.get("error_code") == "LOSSY_WRITE_REFUSED", js
    assert "0x54B->0" in (js.get("error") or js.get("message") or "")
    assert existing_dxf.read_bytes() == b"KEEP_ME_INTACT_CLI"

    # 4. MCP cad_annotate(strict_lossless=true) refuses DXF and preserves existing target
    existing_mcp = tmp_path / "tb_mcp_strict.dxf"
    existing_mcp.write_bytes(b"KEEP_ME_INTACT_MCP")
    req = json.dumps({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "cad_annotate",
            "arguments": {
                "file": str(src),
                "out": str(existing_mcp),
                "notes": [{"x": 0.0, "y": 0.0, "message": "MCP_STRICT"}],
                "strict_lossless": True,
            },
        },
    }) + "\n"
    cp = subprocess.run(
        [str(_cli_bin()), "mcp", "--workspace", str(tmp_path)],
        input=req,
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert cp.returncode == 0, cp.stderr
    resp = json.loads(cp.stdout.strip().splitlines()[0])
    assert resp["result"]["isError"] is True
    assert "LOSSY_WRITE_REFUSED" in resp["result"]["content"][0]["text"]
    assert existing_mcp.read_bytes() == b"KEEP_ME_INTACT_MCP"

    # 5. PyO3 annotate_review_dxf_json(strict_lossless=True) refuses DXF and preserves target
    existing_py = tmp_path / "tb_pyo3_strict.dxf"
    existing_py.write_bytes(b"KEEP_ME_INTACT_PYO3")
    with pytest.raises(Exception, match="LOSSY_WRITE_REFUSED"):
        _rust_core.annotate_review_dxf_json(
            str(src),
            str(existing_py),
            json.dumps([{"x": 0.0, "y": 0.0, "message": "PYO3_STRICT"}]),
            False,
            None,
            "Model",
            False,
            False,
            True,
        )
    assert existing_py.read_bytes() == b"KEEP_ME_INTACT_PYO3"

    # Original file hash untouched & zero stray temp files
    assert _sha256(src) == src_sha
    stray = [p.name for p in tmp_path.iterdir() if p.name.startswith(".cad-review-")]
    assert stray == [], f"leftover temp files: {stray}"


def test_public_15_dwgs_writeback_matrix_and_source_hash_integrity(tmp_path: Path) -> None:
    xref_copy = tmp_path / "xref_office"
    shutil.copytree(PUB_DIR / "xref_office", xref_copy)

    # Known upstream format boundaries (honestly flagged & refused under strict lossless)
    expected_dxf_loss = {
        "sample_AC1014.dwg": "entity_attributes(2:",
        "title_block-iso.dwg": "xdata_dangling_handle_zeroed",
        "new-office-layout-with-xref.dwg": "objects(1)",
    }
    expected_dwg_loss = {
        "sample_AC1018.dwg": "entity_attributes(2:",
        "sample_AC1014.dwg": "objects(",
        "sample_AC1015.dwg": "objects(",
    }

    dwgs = sorted(PUB_DIR.glob("*.dwg")) + sorted((PUB_DIR / "xref_office").glob("*.dwg"))
    assert len(dwgs) == 15

    for dwg in dwgs:
        src = (xref_copy / dwg.name) if dwg.parent.name == "xref_office" else dwg
        out_dir = xref_copy if dwg.parent.name == "xref_office" else tmp_path
        before_sha = _sha256(src)

        # DXF path (default + strict)
        out_dxf = out_dir / f"{dwg.stem}_out.dxf"
        rc, js, err = _run_cli(
            "annotate", str(src), "-o", str(out_dxf), "--note", "0,0,MATRIX", "--json"
        )
        assert rc == 0, f"{dwg.name} DXF failed: {err} {js}"
        assert js is not None
        if dwg.name in expected_dxf_loss:
            token = expected_dxf_loss[dwg.name]
            assert js["degraded"] is True
            assert any(token in w for w in js["write_warnings"]), f"{dwg.name}: {js}"
            out_dxf_s = out_dir / f"{dwg.stem}_strict.dxf"
            out_dxf_s.write_bytes(b"PRE_DXF")
            rc_s, js_s, _ = _run_cli(
                "annotate", str(src), "-o", str(out_dxf_s),
                "--note", "0,0,MATRIX", "--strict-lossless", "--json",
            )
            assert rc_s != 0 and (js_s or {}).get("error_code") == "LOSSY_WRITE_REFUSED"
            assert out_dxf_s.read_bytes() == b"PRE_DXF"
        else:
            assert js["degraded"] is False, f"{dwg.name} unexpected DXF degradation: {js}"
            assert js["write_warnings"] == [], f"{dwg.name} unexpected DXF warnings: {js}"

        # DWG path (default strict)
        out_dwg = out_dir / f"{dwg.stem}_out.dwg"
        rc_w, js_w, err_w = _run_cli(
            "annotate", str(src), "-o", str(out_dwg), "--note", "0,0,MATRIX", "--json"
        )
        if dwg.name in expected_dwg_loss:
            token = expected_dwg_loss[dwg.name]
            assert rc_w != 0, f"{dwg.name} expected DWG strict refusal, got {js_w}"
            assert (js_w or {}).get("error_code") == "LOSSY_DWG_WRITE_REFUSED", js_w
            assert token in ((js_w or {}).get("error") or (js_w or {}).get("message") or "")
            assert not out_dwg.exists()
            if dwg.name == "sample_AC1018.dwg":
                rc_opt, opt, _ = _run_cli(
                    "annotate", str(src), "-o", str(out_dwg), "--note", "0,0,MATRIX",
                    "--allow-lossy-dwg", "--json",
                )
                assert rc_opt == 0 and out_dwg.is_file()
                assert opt["degraded"] is True
                assert any(token in warning for warning in opt["write_warnings"])
        else:
            assert rc_w == 0, f"{dwg.name} DWG failed: {err_w} {js_w}"
            assert js_w is not None and js_w["degraded"] is False, f"{dwg.name}: {js_w}"
            # Secondary open & second-pass DWG annotation
            out_dwg2 = out_dir / f"{dwg.stem}_out_p2.dwg"
            rc2, js2, err2 = _run_cli(
                "annotate", str(out_dwg), "-o", str(out_dwg2),
                "--note", "10,10,PASS2", "--strict-lossless", "--json",
            )
            assert rc2 == 0, f"{dwg.name} pass2 DWG failed: {err2} {js2}"
            assert js2 is not None and js2["degraded"] is False

        assert _sha256(src) == before_sha, f"Source mutated for {dwg.name}"


def test_cli_concurrent_same_target_writes_stay_atomic(tmp_path: Path) -> None:
    src = PUB_DIR / "lineweights.dwg"
    target = tmp_path / "shared_cli_out.dxf"
    target.write_bytes(b"INITIAL_TARGET")
    before_sha = _sha256(src)

    def _worker(idx: int) -> tuple[int, dict | None, str]:
        return _run_cli(
            "annotate", str(src), "-o", str(target),
            "--note", f"{idx},{idx},CONC_{idx}", "--strict-lossless", "--json",
        )

    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
        results = list(pool.map(_worker, range(6)))

    for idx, (rc, js, err) in enumerate(results):
        assert rc == 0, f"worker {idx} failed: {err} {js}"
        assert js is not None and js["ok"] is True and js["degraded"] is False

    # Final file must open cleanly and contain exactly one winner's review callout
    rc_i, js_i, err_i = _run_cli("query", str(target), "--layer", "AI_REVIEW_NOTES", "--type", "TEXT", "--json")
    assert rc_i == 0, err_i
    ents = (js_i or {}).get("entities", [])
    assert len(ents) == 1 and ents[0]["text"].startswith("CONC_"), ents
    assert _sha256(src) == before_sha
    stray = [p.name for p in tmp_path.iterdir() if p.name.startswith(".cad-review-")]
    assert stray == [], f"leftover temp files: {stray}"
