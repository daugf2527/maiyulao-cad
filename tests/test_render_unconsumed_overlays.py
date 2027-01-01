"""#1341: `render --labels-json` / `--grid` on a route that never consumes them is refused.

Only the single-image raster route writes the labels sidecar; SVG, tiles and preview never draw
the coordinate grid, and `--export-cad-dir` without a `.pdf` output writes CAD sheets only. The
combined frame PDFs (`frames_all.pdf`, the `--export-cad-dir` `.pdf`) now draw `--grid` like the
per-frame outputs of the same run instead of hard-coding it off. Those combinations used to exit 0 with the option silently dropped and a
stale labels file from an earlier render left untouched; they must now fail with InvalidArgs
(exit 2) before anything is written, while the routes that do consume them keep working.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

import ezdxf
import pytest

ROOT = Path(__file__).resolve().parents[1]


def _cli_bin() -> str:
    for env_key in ("MAIYULAO_CAD_BIN", "CADPEEK_CLI_BIN", "CAD_BIN"):
        val = os.environ.get(env_key, "").strip()
        if val and Path(val).is_file():
            return val
    target = ROOT / "rust" / "cadpeek_rs" / "target"
    for profile in ("debug", "release"):
        cand = target / profile / "maiyulao-cad"
        if cand.is_file():
            return str(cand)
    pytest.skip("maiyulao-cad binary not found; build CLI or set MAIYULAO_CAD_BIN")


def _run(*args: str) -> subprocess.CompletedProcess[str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith(("CADPEEK_", "MAIYULAO_"))}
    return subprocess.run(
        [_cli_bin(), "render", *args, "--json"],
        capture_output=True,
        text=True,
        env=env,
        timeout=60,
    )


@pytest.fixture()
def drawing(tmp_path: Path) -> Path:
    path = tmp_path / "plan.dxf"
    doc = ezdxf.new("R2010", units=4)
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (120, 0), (120, 80), (0, 80)], close=True)
    msp.add_text("LABEL_ALPHA", dxfattribs={"height": 6.0, "insert": (20.0, 30.0)})
    doc.saveas(path)
    return path


def _routes(tmp_path: Path) -> dict[str, list[str]]:
    return {
        "svg": ["-o", str(tmp_path / "x.svg")],
        "svg_format": ["-o", str(tmp_path / "x_svg"), "--format", "svg"],
        "pdf": ["-o", str(tmp_path / "x.pdf")],
        "split_frames": ["-o", str(tmp_path / "frames"), "--split-frames"],
        "tiles": ["-o", str(tmp_path / "tiles"), "--tiles", "--max-zoom", "0"],
        "preview": ["-o", str(tmp_path / "thumb.png"), "--preview"],
    }


def _assert_refused(cp: subprocess.CompletedProcess[str], needle: str) -> None:
    assert cp.returncode == 2, (cp.returncode, cp.stdout, cp.stderr)
    blob = cp.stdout + cp.stderr
    assert "INVALID_ARGS" in blob or "InvalidArgs" in blob, blob
    assert needle in blob, blob


@pytest.mark.parametrize(
    "route", ["svg", "svg_format", "pdf", "split_frames", "tiles", "preview"]
)
def test_labels_json_refused_on_routes_that_do_not_write_it(
    drawing: Path, tmp_path: Path, route: str
) -> None:
    labels = tmp_path / "labels.json"
    cp = _run(str(drawing), *_routes(tmp_path)[route], "--labels-json", str(labels))
    _assert_refused(cp, "labels_json")
    assert not labels.exists()


@pytest.mark.parametrize("route", ["svg", "svg_format", "tiles", "preview"])
def test_grid_refused_on_routes_that_do_not_draw_it(
    drawing: Path, tmp_path: Path, route: str
) -> None:
    args = _routes(tmp_path)[route]
    cp = _run(str(drawing), *args, "--grid")
    _assert_refused(cp, "grid")
    assert not Path(args[1]).exists()


def test_stale_labels_sidecar_is_not_left_masquerading_as_fresh(
    drawing: Path, tmp_path: Path
) -> None:
    labels = tmp_path / "labels.json"
    ok = _run(str(drawing), "-o", str(tmp_path / "big.png"), "--max-px", "1200", "--labels-json", str(labels))
    assert ok.returncode == 0, ok.stderr
    before = labels.read_bytes()
    assert json.loads(before)["label_count"] >= 1

    svg = tmp_path / "small.svg"
    cp = _run(str(drawing), "-o", str(svg), "--max-px", "600", "--labels-json", str(labels))
    _assert_refused(cp, "labels_json")
    assert not svg.exists()
    assert labels.read_bytes() == before


def test_consuming_routes_keep_accepting_labels_and_grid(drawing: Path, tmp_path: Path) -> None:
    labels = tmp_path / "labels.json"
    png = _run(str(drawing), "-o", str(tmp_path / "x.png"), "--grid", "--labels-json", str(labels))
    assert png.returncode == 0, png.stderr
    assert json.loads(png.stdout)["labels_json"]["out_json_path"]
    assert json.loads(labels.read_text())["label_count"] >= 1

    pdf = _run(str(drawing), "-o", str(tmp_path / "x.pdf"), "--grid")
    assert pdf.returncode == 0, pdf.stderr
    assert (tmp_path / "x.pdf").stat().st_size > 0

    frames = _run(str(drawing), "-o", str(tmp_path / "frames"), "--split-frames", "--grid")
    assert frames.returncode == 0, frames.stderr

    svg = _run(str(drawing), "-o", str(tmp_path / "x.svg"))
    assert svg.returncode == 0, svg.stderr


# --- combined frame PDFs and CAD-only frame export (#1341 follow-up) -------------------------

FRAMED_DWG = ROOT / "tests" / "fixtures" / "public_dwgs" / "title_block-iso.dwg"


def _pdf_text(path: Path) -> str:
    if shutil.which("pdftotext") is None:
        pytest.skip("pdftotext (poppler-utils) not installed")
    cp = subprocess.run(["pdftotext", str(path), "-"], capture_output=True, text=True, timeout=60)
    assert cp.returncode == 0, cp.stderr
    return cp.stdout


@pytest.fixture()
def framed_dwg() -> Path:
    if not FRAMED_DWG.is_file():
        pytest.skip(f"fixture missing: {FRAMED_DWG}")
    return FRAMED_DWG


def _combined_pdf(route: str, dwg: Path, root: Path, grid: bool) -> Path:
    extra = ["--grid"] if grid else []
    if route == "split_frames_pdf":
        out = root / "frames"
        cp = _run(str(dwg), "-o", str(out), "--split-frames", "--format", "pdf", *extra)
        pdf = out / "frames_all.pdf"
    else:
        pdf = root / "frames.pdf"
        cp = _run(str(dwg), "-o", str(pdf), "--export-cad-dir", str(root / "cad"), *extra)
    assert cp.returncode == 0, (cp.stdout, cp.stderr)
    assert pdf.is_file(), cp.stdout
    return pdf


@pytest.mark.parametrize("route", ["split_frames_pdf", "export_cad_pdf"])
def test_combined_frame_pdf_draws_grid(framed_dwg: Path, tmp_path: Path, route: str) -> None:
    """`--grid` used to reach only the per-frame JPG/PDF; the combined PDF hard-coded it off."""
    plain = _pdf_text(_combined_pdf(route, framed_dwg, tmp_path / "plain", grid=False))
    gridded = _pdf_text(_combined_pdf(route, framed_dwg, tmp_path / "grid", grid=True))
    assert gridded != plain, f"{route}: --grid left the combined PDF unchanged"
    # The grid only adds ruler text; every word of the plain sheet is still there.
    assert set(plain.split()) <= set(gridded.split())


def test_split_frames_combined_pdf_matches_per_frame_grid(framed_dwg: Path, tmp_path: Path) -> None:
    pdf = _combined_pdf("split_frames_pdf", framed_dwg, tmp_path, grid=True)
    per_frame = sorted(p for p in pdf.parent.glob("*.pdf") if p.name != "frames_all.pdf")
    assert per_frame, list(pdf.parent.iterdir())
    combined_words = set(_pdf_text(pdf).split())
    for frame_pdf in per_frame:
        assert set(_pdf_text(frame_pdf).split()) <= combined_words, frame_pdf.name


@pytest.mark.parametrize("out_name", ["frames", "frames.png"])
def test_grid_refused_on_cad_only_frame_export(drawing: Path, tmp_path: Path, out_name: str) -> None:
    cad_dir = tmp_path / "cad"
    cp = _run(str(drawing), "-o", str(tmp_path / out_name), "--export-cad-dir", str(cad_dir), "--grid")
    _assert_refused(cp, "grid")
    assert not cad_dir.exists() or not any(cad_dir.iterdir())


def test_cad_only_frame_export_without_grid_still_runs(framed_dwg: Path, tmp_path: Path) -> None:
    cad_dir = tmp_path / "cad"
    cp = _run(str(framed_dwg), "-o", str(tmp_path / "frames"), "--export-cad-dir", str(cad_dir))
    assert cp.returncode == 0, (cp.stdout, cp.stderr)
    assert any(p.suffix in {".dwg", ".dxf"} for p in cad_dir.iterdir())
