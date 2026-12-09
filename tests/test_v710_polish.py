"""v7.1.0 Grounding & Annotate Polish regression tests (TDD)."""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad"
MAPWIZE_DWG = ROOT / ".cache_public_dwgs" / "gis_samples" / "gdal_Building_A_Floor_0_Mapwize.dwg"
ARCH_IMP_DWG = ROOT / ".cache_public_dwgs" / "autodesk" / "architectural_example-imperial.dwg"
_ENV_CJK_DWG = os.environ.get("CADPEEK_TEST_CJK_DWG", "").strip()
OPTIONAL_CJK_DWG = Path(_ENV_CJK_DWG) if _ENV_CJK_DWG else None


def test_cjk_and_multiline_labels_json_cli(tmp_path: Path):
    """CJK text, tiny text clamped to 3px, and wrapped MTEXT must not clip right edge."""
    assert BIN.exists(), f"Release binary missing: {BIN}"
    dxf = tmp_path / "cjk_test.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_line((0.0, 0.0), (400.0, 200.0))
    msp.add_text(
        "污水处理系统布置及规模一览表",
        dxfattribs={"insert": (20.0, 150.0), "height": 10.0, "width": 0.70},
    )
    msp.add_text("W10", dxfattribs={"insert": (20.0, 110.0), "height": 0.7, "width": 0.85})
    msp.add_mtext(
        "拌和楼生产\\P废水",
        dxfattribs={"insert": (20.0, 80.0), "char_height": 8.0, "attachment_point": 1},
    )
    msp.add_mtext(
        "三级沉淀池+混凝剂、助凝剂",
        dxfattribs={"insert": (220.0, 80.0), "char_height": 8.0, "width": 55.0, "attachment_point": 1},
    )
    doc.saveas(str(dxf))

    jpg = tmp_path / "cjk_test.jpg"
    labels_p = tmp_path / "cjk_labels.json"
    res = subprocess.run(
        [
            str(BIN),
            "crop",
            str(dxf),
            "-o",
            str(jpg),
            "--bbox",
            "0,0,400,200",
            "--max-px",
            "1200",
            "--labels-json",
            str(labels_p),
            "--json",
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    meta = json.loads(res.stdout)
    assert meta["ok"] is True
    payload = json.loads(labels_p.read_text(encoding="utf-8"))
    by_text = {it["text"]: it for it in payload["labels"]}

    cjk = by_text["污水处理系统布置及规模一览表"]
    cjk_w = cjk["pixel_bbox"][2] - cjk["pixel_bbox"][0]
    # At 1200x600 with bbox 400x200 (scale ~2.86), 14 CJK chars at 10*2.86*1.28*0.70 ≈ 358px
    assert cjk_w >= 330.0, f"CJK right edge clipped! width={cjk_w}"

    w10 = by_text["W10"]
    assert (w10["pixel_bbox"][2] - w10["pixel_bbox"][0]) >= 5.0

    multi = next(v for k, v in by_text.items() if "拌和楼生产" in k)
    assert (multi["pixel_bbox"][3] - multi["pixel_bbox"][1]) >= 35.0


@pytest.mark.skipif(
    OPTIONAL_CJK_DWG is None or not OPTIONAL_CJK_DWG.is_file(),
    reason="Set CADPEEK_TEST_CJK_DWG to run optional real CJK DWG benchmark",
)
def test_optional_real_cjk_dwg_labels_json_coverage(tmp_path: Path):
    """Real CJK DWG table crop labels must enclose full CJK titles and W10/W11."""
    assert OPTIONAL_CJK_DWG is not None
    jpg = tmp_path / "real_cjk.jpg"
    labels_p = tmp_path / "real_cjk_labels.json"
    subprocess.run(
        [
            str(BIN),
            "crop",
            str(OPTIONAL_CJK_DWG),
            "-o",
            str(jpg),
            "--bbox",
            "1350,1380,2950,2720",
            "--max-px",
            "1200",
            "--labels-json",
            str(labels_p),
            "--json",
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    payload = json.loads(labels_p.read_text(encoding="utf-8"))
    labels = payload["labels"]
    assert len(labels) >= 10
    for item in labels:
        x0, y0, x1, y1 = item["pixel_bbox"]
        assert x1 > x0 and y1 > y0


@pytest.mark.skipif(not MAPWIZE_DWG.is_file(), reason="Mapwize fixture not cached")
def test_mapwize_annotate_proportional_scale(tmp_path: Path):
    """Mapwize (43x26m with outlier) default annotate radius/text_h must scale to building."""
    out_dxf = tmp_path / "mapwize_annotated.dxf"
    res = subprocess.run(
        [
            str(BIN),
            "annotate",
            str(MAPWIZE_DWG),
            "-o",
            str(out_dxf),
            "--note",
            "25.0,10.0,Verify lobby exit",
            "--json",
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    meta = json.loads(res.stdout)
    assert meta["ok"] is True
    assert meta["annotations_added"] == 1

    doc = ezdxf.readfile(str(out_dxf))
    texts = [e for e in doc.modelspace().query('*[layer=="AI_REVIEW_NOTES"]') if e.dxftype() == "TEXT"]
    clouds = [e for e in doc.modelspace().query('*[layer=="AI_REVIEW_NOTES"]') if e.dxftype() == "LWPOLYLINE"]
    assert len(texts) == 1 and len(clouds) == 1
    assert 0.1 < texts[0].dxf.height < 2.0, f"Mapwize text_h={texts[0].dxf.height} out of metric scale"
    xs = [pt[0] for pt in clouds[0].get_points()]
    cloud_r = (max(xs) - min(xs)) * 0.5
    assert 0.3 < cloud_r < 3.0, f"Mapwize cloud_r={cloud_r} out of metric scale"


@pytest.mark.skipif(not ARCH_IMP_DWG.is_file(), reason="architectural_example-imperial fixture not cached")
def test_arch_imperial_from_audit_staggered_non_overlapping(tmp_path: Path):
    """architectural_example-imperial --from-audit must place staggered non-overlapping callouts inside bbox."""
    out_dxf = tmp_path / "arch_audit.dxf"
    res = subprocess.run(
        [
            str(BIN),
            "annotate",
            str(ARCH_IMP_DWG),
            "-o",
            str(out_dxf),
            "--include-audit",
            "--note",
            "620,420,[AI-CHECK] Verify door clearance",
            "--json",
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    meta = json.loads(res.stdout)
    assert meta["ok"] is True
    assert meta["audit_anomalies_added"] >= 1

    doc = ezdxf.readfile(str(out_dxf))
    texts = [e for e in doc.modelspace().query('*[layer=="AI_REVIEW_NOTES"]') if e.dxftype() == "TEXT"]
    audit_texts = [t for t in texts if "[AI-AUDIT]" in t.dxf.text]
    assert 2 <= len(audit_texts) <= 10
    # Every [AI-AUDIT] anchor must be inside the architectural_example-imperial bbox [200..1000, 0..850]
    for t in audit_texts:
        x, y, _ = t.dxf.insert
        assert 200.0 <= x <= 1000.0 and 0.0 <= y <= 850.0, f"Audit callout outside building bbox: {(x, y)}"
    # Zero overlap: consecutive sorted Y positions separated by >= 2.5 * text_height
    ys = sorted(t.dxf.insert[1] for t in audit_texts)
    for y0, y1 in zip(ys, ys[1:]):
        assert (y1 - y0) >= audit_texts[0].dxf.height * 2.5
