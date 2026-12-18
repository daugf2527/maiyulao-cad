"""P0 resource-budget calibration, OS headroom accounting, and error separation tests.

Verifies:
  1. Positive calibration: moderate working-set budget (`CADPEEK_WORKING_SET_MB=96` on `canteen.dwg`,
     2.5 MiB) succeeds on both `query --limit 32` and `measure --only lengths` instead of being
     falsely rejected by the legacy `40x + 16 MiB` (`116.6 MiB`) static pre-read multiplier,
     `RLIMIT_AS` virtual-arena working-set charge (`543.5 MiB`), or Linux OS-headroom double
     subtraction, while preserving exact length conservation.
  2. Negative working-set & RLIMIT_AS guardrails: tight working-set (`CADPEEK_WORKING_SET_MB=36`)
     and tight `RLIMIT_AS` (`256 MiB`) deterministically reject with `RESOURCE_LIMIT` and zero
     signal crashes.
  3. Separation of corrupted/encrypted `.dwg` inputs from resource limits: a non-`AC10xx` binary
     payload with `.dwg` extension reports `PARSE_ERROR` (never `RESOURCE_LIMIT` or `RUNTIME_ERROR`)
     even when `CADPEEK_WORKING_SET_MB` is set below the static pre-read threshold, and a 0-byte
     `.dwg` reports `EMPTY_DRAWING`.
  4. Duplicate raw DXF entity handles & length conservation: physical duplicate group-5 handles in
     an authoring DXF remain losslessly visible in `query` without fabricated `sub_id`, and
     `measure --only lengths` maintains exact `by_layer` / `by_reason` conservation with zero
     non-plottable contribution.
"""
from __future__ import annotations

import json
import math
import os
import resource
import subprocess
import sys
from pathlib import Path

import pytest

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


def _run_cli(args: list[str], *, working_mb: int | None = None, rlimit_as_mb: int | None = None) -> subprocess.CompletedProcess[str]:
    cli = str(_cli_bin())
    env = dict(os.environ, RAYON_NUM_THREADS="1")
    if working_mb is not None:
        env["CADPEEK_WORKING_SET_MB"] = str(working_mb)

    preexec = None
    if rlimit_as_mb is not None and sys.platform == "linux":
        limit_bytes = rlimit_as_mb * 1024 * 1024

        def _set_as() -> None:
            resource.setrlimit(resource.RLIMIT_AS, (limit_bytes, limit_bytes))

        preexec = _set_as

    return subprocess.run(
        [cli, *args],
        env=env,
        preexec_fn=preexec,
        capture_output=True,
        text=True,
        timeout=60,
    )


def test_calibrated_preread_budget_admits_moderate_dwg_and_conserves_lengths() -> None:
    canteen = PUB_DIR / "canteen.dwg"
    assert canteen.is_file()
    # Legacy `size * 40 + 16 MiB` estimated ~116.6 MiB (and 543.5 MiB under RLIMIT_AS) for this
    # 2.5 MiB DWG and rejected at 96 MiB. Calibrated reader + structural budget (~79 MiB combined
    # doc + scene) must admit both query and fast lengths under 96 MiB.
    q_proc = _run_cli(
        ["query", str(canteen), "--layout", "Model", "--limit", "32", "--json"],
        working_mb=96,
        rlimit_as_mb=2048,
    )
    assert q_proc.returncode == 0, f"query failed under 96 MiB budget: {q_proc.stdout} {q_proc.stderr}"
    q_obj = json.loads(q_proc.stdout)
    assert q_obj["ok"] is True
    assert q_obj["returned"] == min(q_obj["total"], 32)
    assert q_obj["offset"] == 0

    l_proc = _run_cli(
        ["measure", str(canteen), "--layout", "Model", "--only", "lengths", "--json"],
        working_mb=96,
        rlimit_as_mb=2048,
    )
    assert l_proc.returncode == 0, f"lengths failed under 96 MiB budget: {l_proc.stdout} {l_proc.stderr}"
    l_obj = json.loads(l_proc.stdout)
    assert l_obj["ok"] is True
    total_len = float(l_obj["total_linear_length"])
    reasons = l_obj["length_basis"]["by_reason"]
    layers = l_obj["by_layer"]
    sum_reasons = math.fsum(float(v["length"]) for v in reasons.values())
    sum_layers = math.fsum(float(v["total_length"]) for v in layers)
    assert math.isclose(sum_reasons, total_len, rel_tol=1e-8, abs_tol=1e-8)
    assert math.isclose(sum_layers, total_len, rel_tol=1e-8, abs_tol=1e-8)
    for excluded in ("occluded", "nonplot", "excluded_type", "invalid_length"):
        if excluded in reasons:
            assert float(reasons[excluded]["length"]) == 0.0


def test_over_budget_dwg_and_tight_rlimit_as_still_reject_cleanly() -> None:
    canteen = PUB_DIR / "canteen.dwg"
    # 1. Working-set budget below reader + structural requirement -> controlled RESOURCE_LIMIT
    tight_ws = _run_cli(
        ["query", str(canteen), "--layout", "Model", "--limit", "32", "--json"],
        working_mb=36,
    )
    assert tight_ws.returncode == 1, f"expected clean exit 1, got {tight_ws.returncode}"
    ws_err = json.loads(tight_ws.stdout)
    assert ws_err["ok"] is False
    assert ws_err["error_code"] == "RESOURCE_LIMIT", ws_err

    # 2. Tight Linux RLIMIT_AS -> controlled RESOURCE_LIMIT without signal abort
    if sys.platform == "linux":
        tight_as = _run_cli(
            ["query", str(canteen), "--layout", "Model", "--limit", "32", "--json"],
            working_mb=1536,
            rlimit_as_mb=256,
        )
        assert tight_as.returncode >= 0, f"killed by signal {-tight_as.returncode}"
        assert tight_as.returncode != 0
        as_err = json.loads(tight_as.stdout)
        assert as_err["error_code"] == "RESOURCE_LIMIT", as_err


def test_non_dwg_or_encrypted_container_reports_parse_error_before_resource_limit(tmp_path: Path) -> None:
    # Even when working-set budget is tiny (e.g. 8 MiB) relative to file size (2 MiB * 12 + 32 = 56 MiB),
    # a non-AC10 binary/encrypted container must be classified as PARSE_ERROR, never RESOURCE_LIMIT.
    fake_dwg = tmp_path / "opaque_container.dwg"
    fake_dwg.write_bytes(b"\x89OPAQUE_CONTAINER_HDR\x00\x01\x02\x03" + b"\x00" * (2 * 1024 * 1024))

    res = _run_cli(
        ["query", str(fake_dwg), "--layout", "Model", "--limit", "32", "--json"],
        working_mb=8,
    )
    assert res.returncode == 1
    payload = json.loads(res.stdout)
    assert payload["ok"] is False
    assert payload["error_code"] == "PARSE_ERROR", f"expected PARSE_ERROR, got {payload}"

    empty_dwg = tmp_path / "zero.dwg"
    empty_dwg.write_bytes(b"")
    res_empty = _run_cli(["query", str(empty_dwg), "--layout", "Model", "--limit", "32", "--json"])
    assert res_empty.returncode == 1
    empty_payload = json.loads(res_empty.stdout)
    assert empty_payload["error_code"] == "EMPTY_DRAWING", empty_payload


def test_duplicate_dxf_handles_preserved_and_nonplot_length_excluded(tmp_path: Path) -> None:
    # Minimal synthetic R12-style DXF where two distinct TEXT records share handle 2A0
    # and Defpoints carries a non-plottable line that must contribute 0 to measured length.
    dxf_content = (
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1009\n0\nENDSEC\n"
        "0\nSECTION\n2\nTABLES\n"
        "0\nTABLE\n2\nLAYER\n70\n2\n"
        "0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n"
        "0\nLAYER\n2\nDefpoints\n70\n0\n62\n7\n6\nCONTINUOUS\n"
        "0\nENDTAB\n0\nENDSEC\n"
        "0\nSECTION\n2\nENTITIES\n"
        "0\nTEXT\n5\n2A0\n8\n0\n10\n10.0\n20\n20.0\n30\n0.0\n40\n2.5\n1\nALPHA\n"
        "0\nTEXT\n5\n2A0\n8\n0\n10\n10.0\n20\n20.0\n30\n0.0\n40\n2.5\n1\nALPHA\n"
        "0\nLINE\n5\n2B1\n8\n0\n10\n0.0\n20\n0.0\n30\n0.0\n11\n25.0\n21\n0.0\n31\n0.0\n"
        "0\nLINE\n5\n2B2\n8\nDefpoints\n10\n0.0\n20\n5.0\n30\n0.0\n11\n100.0\n21\n5.0\n31\n0.0\n"
        "0\nENDSEC\n0\nEOF\n"
    )
    dxf_path = tmp_path / "dup_handle.dxf"
    dxf_path.write_text(dxf_content, encoding="ascii")

    q_res = _run_cli(["query", str(dxf_path), "--layout", "Model", "--limit", "32", "--json"])
    assert q_res.returncode == 0, q_res.stderr
    q_obj = json.loads(q_res.stdout)
    dup_rows = [e for e in q_obj["entities"] if e["handle_hex"] == "2A0"]
    assert len(dup_rows) == 2
    assert all(e.get("sub_id") is None for e in dup_rows)

    l_res = _run_cli(["measure", str(dxf_path), "--layout", "Model", "--only", "lengths", "--json"])
    assert l_res.returncode == 0, l_res.stderr
    l_obj = json.loads(l_res.stdout)
    assert math.isclose(float(l_obj["total_linear_length"]), 25.0, rel_tol=1e-9, abs_tol=1e-9)
    assert l_obj["length_basis"]["by_reason"]["nonplot"]["count"] == 1
    assert float(l_obj["length_basis"]["by_reason"]["nonplot"]["length"]) == 0.0
