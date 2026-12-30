"""importPdf admits large single-page content streams by working-set budget (#1008).

`render` (krilla) writes a whole sheet into one FlateDecode page stream, so big drawings exceed
the old fixed 64 MiB ceiling that importPdf enforced after hayro had already inflated the stream.
Admission now measures the decoded size first and charges it to the working-set budget, while
the `q`-nesting guard (hayro#1392) keeps rejecting hostile streams.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import random
import subprocess
import zlib

import pytest

LEGACY_CAP = 64 * 1024 * 1024


def _cli_bin() -> str:
    for key in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        binary = os.environ.get(key)
        if binary and Path(binary).is_file():
            return binary
    for profile in ("ci", "release", "debug"):
        fallback = Path(__file__).parents[1] / f"rust/cadpeek_rs/target/{profile}/maiyulao-cad"
        if fallback.is_file():
            return str(fallback)
    pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")


def _write_one_page_pdf(path: Path, content: bytes) -> None:
    data = zlib.compress(content, 1)
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 1190.55 841.89] /Contents 4 0 R /Resources << >> >>",
        b"<< /Length %d /Filter /FlateDecode >>\nstream\n" % len(data) + data + b"\nendstream",
    ]
    pdf = bytearray(b"%PDF-1.7\n")
    offsets = []
    for i, obj in enumerate(objects, 1):
        offsets.append(len(pdf))
        pdf += b"%d 0 obj\n" % i + obj + b"\nendobj\n"
    xref = len(pdf)
    pdf += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1)
    for off in offsets:
        pdf += b"%010d 00000 n \n" % off
    pdf += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objects) + 1, xref)
    path.write_bytes(bytes(pdf))


def _sheet_content(min_bytes: int) -> bytes:
    rng = random.Random(1008)
    block = b"".join(
        b"%.3f %.3f m %.3f %.3f l S\n"
        % (x, y, x + rng.uniform(-5, 5), y + rng.uniform(-5, 5))
        for x, y in ((rng.uniform(10, 1180), rng.uniform(10, 830)) for _ in range(512))
    )
    return b"0.1 w 0 0 0 RG\n" + block * (min_bytes // len(block) + 1)


def _import_pdf(workspace: Path, pdf_name: str, out_name: str, working_set_mb: int | None = None) -> dict:
    env = {k: v for k, v in os.environ.items() if not k.startswith(("CADPEEK_", "MAIYULAO_"))}
    if working_set_mb is not None:
        env["MAIYULAO_WORKING_SET_MB"] = str(working_set_mb)
    code = f'return cad.importPdf("{pdf_name}", "{out_name}", {{ scale: "paper" }})'
    proc = subprocess.run(
        [_cli_bin(), "eval", "--workspace", str(workspace), "--code", code, "--json"],
        capture_output=True,
        env=env,
        timeout=600,
        check=False,
    )
    return json.loads(proc.stdout)


@pytest.fixture(scope="module")
def big_sheet(tmp_path_factory: pytest.TempPathFactory) -> Path:
    ws = tmp_path_factory.mktemp("pdf1008")
    content = _sheet_content(70 * 1024 * 1024)
    assert len(content) > LEGACY_CAP
    _write_one_page_pdf(ws / "big.pdf", content)
    return ws


def test_import_pdf_admits_single_page_stream_beyond_legacy_64mib(big_sheet: Path) -> None:
    res = _import_pdf(big_sheet, "big.pdf", "big_back.dwg")
    assert res.get("ok") is True, res.get("message")
    assert res["result"]["vector_entities"] > 0
    assert (big_sheet / "big_back.dwg").is_file()


def test_import_pdf_over_working_set_budget_reports_byte_count(big_sheet: Path) -> None:
    res = _import_pdf(big_sheet, "big.pdf", "over_budget.dwg", working_set_mb=48)
    assert res.get("ok") is False
    msg = res.get("message", "")
    assert "ResourceLimitExceeded" in msg and "PDF page content stream" in msg, msg
    assert any(tok.isdigit() and int(tok) > 48 * 1024 * 1024 for tok in msg.split()), msg
    assert not (big_sheet / "over_budget.dwg").exists()


@pytest.mark.parametrize(("depth", "ok"), [(512, True), (513, False)])
def test_import_pdf_keeps_q_depth_guard_at_boundary(tmp_path: Path, depth: int, ok: bool) -> None:
    body = b"q " * depth + b"0.1 w 10 10 m 200 200 l S\n" + b"Q " * depth
    _write_one_page_pdf(tmp_path / "nested.pdf", body)
    res = _import_pdf(tmp_path, "nested.pdf", "nested.dwg")
    if ok:
        assert res.get("ok") is True, res.get("message")
    else:
        assert res.get("ok") is False
        assert "stack depth" in res.get("message", ""), res
