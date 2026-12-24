"""Explicit cropping must not silently export uncropped frame PDFs."""

import json
import os
from pathlib import Path
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")
BBOX = [0, 0, 430, 300]
NORM = [0, 0, 0.3, 1]
ERROR = "split-frame PDF export does not support bbox or norm"


@pytest.fixture
def drawing(tmp_path):
    doc = ezdxf.new("R2018", units=4)
    model = doc.modelspace()
    for sheet, x in enumerate((0, 1000), start=1):
        model.add_lwpolyline([(x, 0), (x + 420, 0), (x + 420, 297), (x, 297)], close=True)
        model.add_line((x + 30, 30), (x + 300, 200))
        for y, label in ((70, f"SHEET-{sheet}"), (140, "PLAN"), (210, "REV A")):
            model.add_text(label, height=8).set_placement((x + 40, y))
    path = tmp_path / "frames.dxf"
    doc.saveas(path)
    return path


@pytest.fixture
def binary():
    target = Path(__file__).parents[1] / "rust/cadpeek_rs/target"
    if path := os.environ.get("MAIYULAO_CAD_BIN"):
        return path
    for profile in ("debug", "release"):
        path = target / profile / "maiyulao-cad"
        if path.is_file():
            return path
    pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")


def _run(binary, *args, stdin=None):
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("MAIYULAO_", "CADPEEK_"))}
    return subprocess.run([binary, *args], env=env, input=stdin, capture_output=True,
                          text=True, timeout=30, check=False)


def _mcp(binary, drawing, name, out, **opts):
    arguments = dict(
        file=str(drawing), out=str(out), layout="Model", no_rotate=True, **opts,
    )
    if name == "cad_render" and arguments.get("split_frames"):
        arguments["format"] = "pdf"
    payload = json.dumps({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": arguments},
    }) + "\n"
    profile = "core" if name == "cad_render" else "full"
    process = _run(binary, "mcp", "--profile", profile, "--workspace", drawing.parent,
                   stdin=payload)
    assert process.returncode == 0, process.stderr
    return json.loads(process.stdout)["result"]


@pytest.mark.parametrize("verb,crop", [("pdf", "bbox"), ("render", "bbox"), ("render", "norm")])
def test_cli_split_pdf_rejects_explicit_crop(binary, drawing, verb, crop):
    out = drawing.parent / "frames-out"
    value = ",".join(map(str, BBOX if crop == "bbox" else NORM))
    extra = ["--format", "pdf"] if verb == "render" else []
    process = _run(binary, verb, drawing, "--layout", "Model", "--no-rotate",
                   "-o", out, "--split-frames", *extra, "--" + crop, value, "--json")
    assert process.returncode != 0, process.stdout
    assert ERROR in process.stderr
    assert not out.exists()


@pytest.mark.parametrize("tool", ["cad_pdf", "cad_render"])
@pytest.mark.parametrize("key,value", [("bbox", BBOX), ("norm", NORM)])
def test_mcp_split_pdf_rejects_explicit_crop(binary, drawing, tool, key, value):
    out = drawing.parent / "frames-out"
    result = _mcp(binary, drawing, tool, out, split_frames=True, **{key: value})
    assert result["isError"], result
    assert ERROR in result["content"][0]["text"]
    assert not out.exists()




def _pdf_sheet_labels(path):
    import pymupdf

    labels = []
    with pymupdf.open(path) as pdf:
        for page in pdf:
            markers = set(page.get_text().split()) & {"SHEET-1", "SHEET-2"}
            assert len(markers) == 1, (path, markers)
            labels.extend(markers)
    return sorted(labels)

@pytest.mark.parametrize("entry", ["pdf", "render", "cad_pdf", "cad_render"])
def test_split_without_crop_and_unsplit_with_crop_still_work(binary, drawing, entry):
    frame_dir = drawing.parent / "frames-out"
    crop_pdf = drawing.parent / "crop.pdf"
    if entry.startswith("cad_"):
        split_reply = _mcp(binary, drawing, entry, frame_dir, split_frames=True,
                           bbox=None, norm=None)
        crop_reply = _mcp(binary, drawing, entry, crop_pdf, bbox=BBOX)
        assert not split_reply["isError"] and not crop_reply["isError"]
        split = json.loads(split_reply["content"][0]["text"])
        crop = json.loads(crop_reply["content"][0]["text"])
    else:
        common = [entry, drawing, "--layout", "Model", "--no-rotate", "--json"]
        extra = ["--format", "pdf"] if entry == "render" else []
        split_process = _run(binary, *common, "-o", frame_dir, "--split-frames", *extra)
        crop_process = _run(binary, *common, "-o", crop_pdf, "--bbox", "0,0,430,300")
        assert split_process.returncode == 0, split_process.stderr
        assert crop_process.returncode == 0, crop_process.stderr
        split = json.loads(split_process.stdout)
        crop = json.loads(crop_process.stdout)

    assert split["frame_count"] == 2
    assert _pdf_sheet_labels(split["combined_pdf_path"]) == ["SHEET-1", "SHEET-2"]
    sheet_files = [item["pdf_path"] for item in split["items"]]
    assert sorted(_pdf_sheet_labels(path) for path in sheet_files) == [["SHEET-1"], ["SHEET-2"]]
    assert len(crop["pages"]) == 1
    assert crop["pages"][0]["bbox"] == BBOX
    assert crop_pdf.read_bytes().startswith(b"%PDF-")


def test_unsplit_normalized_pdf_still_crops(binary, drawing):
    out = drawing.parent / "normalized.pdf"
    process = _run(binary, "render", drawing, "--layout", "Model", "--no-rotate",
                   "-o", out, "--norm", "0,0,0.3,1", "--json")
    assert process.returncode == 0, process.stderr
    page, = json.loads(process.stdout)["pages"]
    assert page["bbox"][2] < 500

    for tool in ("cad_pdf", "cad_render"):
        target = drawing.parent / f"{tool}.pdf"
        reply = _mcp(binary, drawing, tool, target, norm=NORM)
        assert not reply["isError"], reply
        assert json.loads(reply["content"][0]["text"])["pages"] == [page]
        assert target.read_bytes().startswith(b"%PDF-")
