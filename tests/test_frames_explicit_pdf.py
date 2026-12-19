"""An explicit combined sheet PDF must not silently fail or fall back."""
import json
import os
from pathlib import Path
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")


@pytest.fixture
def frames_cli(tmp_path):
    binary = os.environ.get("MAIYULAO_CAD_BIN")
    if not binary:
        binary = Path(__file__).parents[1] / "rust/cadpeek_rs/target/debug/maiyulao-cad"
        if not binary.is_file():
            pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")

    (tmp_path / ".git").mkdir()
    drawing = tmp_path / "two-sheets.dxf"
    doc = ezdxf.new("R2010", units=4)
    model = doc.modelspace()
    for i, x in enumerate((0, 1000), start=1):
        model.add_lwpolyline([(x, 0), (x + 841, 0), (x + 841, 594), (x, 594)], close=True)
        model.add_text(f"SHEET-{i:02}", height=12).set_placement((x + 100, 300))
    doc.saveas(drawing)

    def run(pdf, out_dir):
        args = [binary, "frames", drawing, "--layout", "Model", "--no-rotate",
                "--export-pdf", pdf, "--max-px", "300", "--json"]
        if out_dir is not None:
            args.extend(["--export-dir", out_dir])
        result = subprocess.run(args, capture_output=True, timeout=30)
        return result.returncode, json.loads(result.stdout)

    return run


@pytest.mark.parametrize("per_sheet", [False, True])
def test_explicit_pdf_rejects_directory_before_frame_writes(tmp_path, frames_cli, per_sheet):
    target = tmp_path / "existing.pdf"
    target.mkdir()
    marker = target / "keep.txt"
    marker.write_bytes(b"keep")
    sheets = tmp_path / "sheets"
    code, result = frames_cli(target, sheets if per_sheet else None)

    assert code != 0, f"explicit PDF directory incorrectly reported success: {result}"
    assert result["error_code"] == "INVALID_ARGS"
    assert target.name in result["message"]
    assert not sheets.exists()
    assert marker.read_bytes() == b"keep"


@pytest.mark.parametrize("per_sheet", [False, True])
def test_explicit_pdf_does_not_swallow_publication_failure(tmp_path, frames_cli, per_sheet):
    blocked_parent = tmp_path / "file-not-directory"
    blocked_parent.write_bytes(b"keep")
    sheets = tmp_path / "sheets"
    code, result = frames_cli(blocked_parent / "requested.pdf", sheets if per_sheet else None)

    assert code != 0, f"explicit PDF publication failure incorrectly reported success: {result}"
    assert "PDF directory" in result["message"]
    assert blocked_parent.read_bytes() == b"keep"


@pytest.mark.parametrize("per_sheet", [False, True])
def test_explicit_pdf_reports_requested_path(tmp_path, frames_cli, per_sheet):
    target = tmp_path / "requested.pdf"
    sheets = tmp_path / "sheets"
    code, result = frames_cli(target, sheets if per_sheet else None)

    assert code == 0, result
    assert result["frame_count"] >= 1
    assert result["combined_pdf_path"] == str(target)
    assert target.read_bytes().startswith(b"%PDF-")
    assert (sheets / "frames.json").is_file() == per_sheet
