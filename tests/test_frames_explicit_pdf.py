"""An explicit combined sheet PDF must not silently fail or fall back."""
import json
import os
import subprocess
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")


@pytest.fixture
def split_frames_pdf_cli(tmp_path):
    binary = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if not binary:
        root = Path(__file__).resolve().parents[1] / "rust/cadpeek_rs/target"
        candidates = [p for p in root.glob("*/maiyulao-cad") if p.is_file()]
        if not candidates:
            pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
        binary = str(max(candidates, key=lambda p: p.stat().st_mtime_ns))

    (tmp_path / ".git").mkdir()
    drawing = tmp_path / "two-sheets.dxf"
    doc = ezdxf.new("R2010", units=4)
    model = doc.modelspace()
    for i, x in enumerate((0, 1000), start=1):
        model.add_lwpolyline([(x, 0), (x + 841, 0), (x + 841, 594), (x, 594)], close=True)
        model.add_text(f"SHEET-{i:02}", height=12).set_placement((x + 100, 300))
    doc.saveas(drawing)

    def run(out_dir):
        args = [
            binary,
            "render",
            str(drawing),
            "--layout",
            "Model",
            "--no-rotate",
            "--split-frames",
            "--format",
            "pdf",
            "-o",
            str(out_dir),
            "--max-px",
            "300",
            "--json",
        ]
        result = subprocess.run(args, capture_output=True, timeout=30)
        return result.returncode, json.loads(result.stdout)

    return run


def test_explicit_pdf_rejects_directory_before_frame_writes(tmp_path, split_frames_pdf_cli):
    sheets = tmp_path / "sheets"
    target = sheets / "frames_all.pdf"
    target.mkdir(parents=True)
    marker = target / "keep.txt"
    marker.write_bytes(b"keep")
    code, result = split_frames_pdf_cli(sheets)

    assert code != 0, f"explicit PDF directory incorrectly reported success: {result}"
    assert result["error_code"] == "INVALID_ARGS"
    assert target.name in result["message"]
    assert list(sheets.iterdir()) == [target]
    assert marker.read_bytes() == b"keep"


def test_explicit_pdf_does_not_swallow_publication_failure(tmp_path, split_frames_pdf_cli):
    blocked_parent = tmp_path / "file-not-directory"
    blocked_parent.write_bytes(b"keep")
    sheets = blocked_parent / "sheets"
    code, result = split_frames_pdf_cli(sheets)

    assert code != 0, f"explicit PDF publication failure incorrectly reported success: {result}"
    assert result["error_code"] in {"INVALID_ARGS", "RUNTIME_ERROR"}
    assert blocked_parent.read_bytes() == b"keep"


def test_explicit_pdf_reports_requested_path(tmp_path, split_frames_pdf_cli):
    sheets = tmp_path / "sheets"
    code, result = split_frames_pdf_cli(sheets)

    assert code == 0, result
    assert result["frame_count"] >= 1
    expected_pdf = sheets / "frames_all.pdf"
    assert result["combined_pdf_path"] == str(expected_pdf)
    assert expected_pdf.read_bytes().startswith(b"%PDF-")
    assert (sheets / "frames.json").is_file()
