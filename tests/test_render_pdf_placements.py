"""The Python PDF exporter must preserve the same INSERT hierarchy as the CLI."""
import json
import os
from pathlib import Path
import shutil
import subprocess


def _cli(*args):
    result = subprocess.run(
        [os.environ["MAIYULAO_CAD_BIN"], *args, "--json"],
        capture_output=True, text=True, timeout=45,
    )
    assert result.returncode == 0, (result.stdout, result.stderr)
    return json.loads(result.stdout)


def test_render_pdf_recovers_placements_without_a_lineage_log(tmp_path, monkeypatch):
    import cadpeek

    monkeypatch.delenv("CADPEEK_PDF_OCG", raising=False)
    # Copy just the drawing. No sidecar or prior edits supply an origin index.
    fixture = Path(__file__).parent / "fixtures" / "takeoff_bench" / "05_axes_seam_and_schedule.dxf"
    source = tmp_path / "chairs.dxf"
    shutil.copyfile(fixture, source)
    expected = cadpeek.query(source, layout="Model", instances=True)["total"]
    assert expected == 10
    cli_pdf, py_pdf = tmp_path / "cli.pdf", tmp_path / "python.pdf"
    _cli("render", source, "-o", cli_pdf, "--layout", "Model")
    cadpeek.render(source, py_pdf, layout="Model")
    for pdf in (cli_pdf, py_pdf):
        assert b"MaiyulaoPlacementsV1" in pdf.read_bytes(), pdf.name
        recovered = pdf.with_suffix(".dwg")
        _cli("import-pdf", pdf, "-o", recovered)
        assert cadpeek.query(recovered, instances=True)["total"] == expected, pdf.name

    # A subsequent drawing with no INSERTs must not inherit the previous table.
    plain = tmp_path / "plain.dxf"
    cadpeek.create({"units": "mm", "entities": [
        {"type": "line", "from": [0, 0], "to": [3, 2]},
    ]}, plain)
    plain_pdf = tmp_path / "plain.pdf"
    cadpeek.render(plain, plain_pdf)
    assert b"MaiyulaoPlacementsV1" not in plain_pdf.read_bytes()
