"""Phase 5 integration regression tests:
- ObjectDBX custom object enabler provenance (source, handle, geometry_status, usable_primitives, warnings)
- Unmatched custom entity visibility (no silent drops)
- Proxy / custom entity bounding boxes never contribute to net closed-loop area across measure / loops / audit
- doc_loader domain-hook decoupling & P2 architecture gate enforcement
"""
from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import pytest
import common

REPO = Path(__file__).resolve().parents[1]


def _cli_bin() -> Path:
    for key in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        val = os.environ.get(key)
        if val and Path(val).is_file():
            return Path(val)
    dbg = REPO / "rust/cadpeek_rs/target/debug/maiyulao-cad"
    if dbg.is_file():
        return dbg
    return REPO / "rust/cadpeek_rs/target/release/maiyulao-cad"


def _run_cli(*args: str, timeout: float = 30.0) -> tuple[int, dict | None, str]:
    cp = subprocess.run(
        [str(_cli_bin()), *args],
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    js = None
    try:
        js = json.loads(cp.stdout)
    except Exception:
        pass
    return cp.returncode, js, cp.stderr


def _build_mixed_vertical_custom_dxf(path: Path, include_native_rect: bool) -> None:
    """Minimal valid ASCII DXF containing TArch, AcadArch, Civil3D, an unmatched custom entity,
    and optionally a native 100x50 closed LWPOLYLINE (area = 5000.0)."""
    native_part = ""
    if include_native_rect:
        native_part = (
            "0\nLWPOLYLINE\n5\n200\n8\n0\n100\nAcDbEntity\n100\nAcDbPolyline\n"
            "90\n4\n70\n1\n"
            "10\n500.0\n20\n500.0\n"
            "10\n600.0\n20\n500.0\n"
            "10\n600.0\n20\n550.0\n"
            "10\n500.0\n20\n550.0\n"
        )
    content = (
        "0\nSECTION\n2\nHEADER\n"
        "9\n$ACADVER\n1\nAC1024\n"
        "9\n$INSUNITS\n70\n4\n"
        "0\nENDSEC\n"
        "0\nSECTION\n2\nENTITIES\n"
        "0\nTCH_WALL\n5\n101\n8\nWALL\n10\n0.0\n20\n0.0\n11\n1000.0\n21\n0.0\n40\n200.0\n"
        "0\nAEC_WALL\n5\n102\n8\nA-WALL\n"
        "0\nAECC_TIN_SURFACE\n5\n103\n8\nC-TOPO\n"
        "0\nVENDOR_UNKNOWN_BOX\n5\n104\n8\nCUSTOM\n"
        f"{native_part}"
        "0\nENDSEC\n0\nEOF\n"
    )
    path.write_text(content, encoding="utf-8")


def test_enabler_provenance_unmatched_and_proxy_zero_net_area_cli(tmp_path: Path) -> None:
    dxf_custom_only = tmp_path / "custom_only.dxf"
    _build_mixed_vertical_custom_dxf(dxf_custom_only, include_native_rect=False)

    # 1. inspect --full surfaces custom_object_enablers with matched + unmatched provenance & warnings
    rc, raw_i, err = _run_cli("inspect", str(dxf_custom_only), "--full", "--json")
    assert rc == 0, err
    assert raw_i is not None
    ji = raw_i.get("inspect", raw_i)
    # doc_loader domain hook must still flag tianzheng_suspected on TCH_WALL
    assert ji["probe"]["tianzheng_suspected"] is True
    assert any("TCH_WALL" in m for m in ji["probe"]["tianzheng_markers"])

    enablers = ji.get("custom_object_enablers")
    assert enablers is not None, f"missing custom_object_enablers in inspect: {sorted(ji.keys())}"
    assert enablers["matched_total"] >= 3
    assert enablers["by_enabler"].get("enabler-tarch", 0) >= 1
    assert enablers["by_enabler"].get("enabler-acad-arch", 0) >= 1
    assert enablers["by_enabler"].get("enabler-civil3d", 0) >= 1
    assert enablers["unmatched_total"] >= 1
    assert any(u["dxf_name"] == "VENDOR_UNKNOWN_BOX" for u in enablers["unmatched_samples"])

    # AcadArch & Civil3D bare entities (lifted by acadrust to ExtendedEntityData::Arch without
    # wall/TIN geometry) must explicitly report source="extended_arch", metadata_only + warnings
    for target_id in ("enabler-acad-arch", "enabler-civil3d"):
        sample = next(s for s in enablers["samples"] if s["enabler_id"] == target_id)
        assert sample["source"] == "extended_arch"
        assert sample["geometry_status"] == "metadata_only"
        assert sample["usable_primitives"] == 0
        assert sample["warnings"], f"{target_id} must emit warning for metadata_only"

    tarch_sample = next(s for s in enablers["samples"] if s["enabler_id"] == "enabler-tarch")
    assert tarch_sample["source"] == "unknown_entity"
    assert tarch_sample["geometry_status"] == "native_decoded"

    unmatched_box = next(u for u in enablers["unmatched_samples"] if u["dxf_name"] == "VENDOR_UNKNOWN_BOX")
    assert unmatched_box["source"] == "unknown_entity"
    assert unmatched_box["has_proxy_graphics"] is False
    assert unmatched_box["usable_primitives"] == 0
    assert unmatched_box["warnings"]

    # 2. Custom/proxy-only drawing MUST produce 0.0 net area across measure / loops / audit
    rc_m, jm, err_m = _run_cli("measure", str(dxf_custom_only), "--json")
    assert rc_m == 0, err_m
    assert jm is not None and common.quantity(jm, "total_net_area") == pytest.approx(0.0, abs=1e-9)

    rc_l, jl, err_l = _run_cli("measure", str(dxf_custom_only), "--loops", "--json")
    assert rc_l == 0, err_l
    assert jl is not None and common.quantity(jl, "total_net_area") == pytest.approx(0.0, abs=1e-9)

    rc_a, ja, err_a = _run_cli("audit", str(dxf_custom_only), "--json")
    assert rc_a == 0, err_a
    assert ja is not None and common.quantity(ja, "total_net_area_cad") == pytest.approx(0.0, abs=1e-9)

    # 3. Mixed with native 100x50 closed rectangle -> exact 5000.0 across measure / loops / audit
    dxf_mixed = tmp_path / "custom_plus_native.dxf"
    _build_mixed_vertical_custom_dxf(dxf_mixed, include_native_rect=True)
    for cmd_args, area_key in [
        (("measure", str(dxf_mixed), "--json"), "total_net_area"),
        (("measure", str(dxf_mixed), "--loops", "--json"), "total_net_area"),
        (("audit", str(dxf_mixed), "--json"), "total_net_area_cad"),
    ]:
        rc_x, jx, err_x = _run_cli(*cmd_args)
        assert rc_x == 0, err_x
        assert jx is not None and jx[area_key] == pytest.approx(5000.0, rel=1e-6), (cmd_args, jx)


def test_unused_tarch_class_registration_does_not_require_fallback(tmp_path: Path) -> None:
    def pairs(*groups):
        return "".join(f"{code}\n{value}\n" for code, value in groups)

    header = pairs((0, "SECTION"), (2, "HEADER"), (9, "$ACADVER"), (1, "AC1024"), (0, "ENDSEC"))

    def classes(*counts: str) -> str:
        return pairs(
            (0, "SECTION"), (2, "CLASSES"), (0, "CLASS"), (1, "TCH_WALL"),
            (2, "TDbWall"), (3, "TArch"), (90, 0), *((91, n) for n in counts),
            (280, 0), (281, 1), (0, "ENDSEC"),
        )

    def line(layer: str = "0") -> str:
        return pairs((0, "LINE"), (5, "101"), (8, layer), (10, 0), (20, 0), (11, 100), (21, 0))

    text = pairs((0, "TEXT"), (5, "102"), (8, "0"), (10, 20), (20, 25), (40, 4), (1, "TArch label"))
    proxy = pairs(
        (0, "ACAD_PROXY_ENTITY"), (5, "103"), (100, "AcDbEntity"), (8, "0"),
        (100, "AcDbProxyEntity"), (90, 498), (91, 500), (95, 25), (70, 0),
        (92, 8), (310, "0800000000000000"), (93, 0), (94, 0),
    )
    unknown = pairs((0, "TCH_WALL"), (5, "104"), (8, "0"), (10, 0), (20, 0),
                    (11, 1000), (21, 0), (40, 200))
    for label, section, entities, want_hint in (
        ("plain", "", line(), False),
        ("registration_only", classes("0"), line(), False),
        ("nonzero", classes("1"), line(), True),
        ("duplicate", classes("0", "1"), line(), True),
        ("no_count", classes(), line(), True),
        ("text", classes("0"), line() + text, True),
        ("layer", classes("0"), line("TCH_WALL_OBJECT"), True),
        ("opaque_proxy", classes("0"), line() + proxy, True),
        ("native_unknown", classes("0"), line() + unknown, True),
    ):
        dxf = tmp_path / f"{label}.dxf"
        dxf.write_text(
            header + section + pairs((0, "SECTION"), (2, "ENTITIES"))
            + entities + pairs((0, "ENDSEC"), (0, "EOF")),
            encoding="ascii",
        )
        rc, payload, stderr = _run_cli("inspect", str(dxf), "--json", "--full")
        assert rc == 0, (label, stderr)
        assert payload is not None, label
        ins = payload["inspect"]
        probe = ins["probe"]
        assert probe["tianzheng_suspected"] is want_hint, (label, probe)
        if not want_hint:
            assert probe["tianzheng_markers"] == []
            assert probe["unknown_entities"] == probe["extended_entities"] == 0
            assert ins["entity_types"] == {"LINE": 1}
            assert ins["needs_oda_fallback"] is False
            assert "custom_object_enablers" not in ins
