"""R1 P0 automated architecture, version-sync, binary-size, and ablation parity gate tests."""
from __future__ import annotations

import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def test_version_sync_gate():
    cp = subprocess.run(
        [sys.executable, str(ROOT / "scripts/ci/sync_versions.py"), "--check"],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    assert cp.returncode == 0, f"Version sync failed:\n{cp.stdout}\n{cp.stderr}"


def test_p2_architecture_kernel_insert_monolith_and_binary_size_gate():
    cmd = [
        sys.executable,
        str(ROOT / "scripts/ci/verify_architecture_gates.py"),
        "--phase",
        "p2",
    ]
    if (ROOT / "rust/cadpeek_rs/target/release/maiyulao-cad").exists():
        cmd.append("--check-binary")
    cp = subprocess.run(
        cmd,
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    assert cp.returncode == 0, f"P2 architecture gate failed:\n{cp.stdout}\n{cp.stderr}"

def test_area_path_guard_rejects_bypasses(tmp_path):
    import runpy

    guard = runpy.run_path(str(ROOT / "scripts/ci/verify_architecture_gates.py"))["check_area_paths"]
    app_src = ROOT / "rust/cadpeek_rs/src"
    scene_src = ROOT / "rust/crates/cad-scene-ir/src"
    (tmp_path / "scene_ir").mkdir()
    for name in (
        "scene_ir.rs",
        "scene_ir/area_engine.rs",
        "scene_ir/paperspace_measure.rs",
        "scene_ir/stitch.rs",
    ):
        (tmp_path / name).write_bytes((scene_src / name).read_bytes())
    for name in ("topology.rs", "measure_search.rs"):
        (tmp_path / name).write_bytes((app_src / name).read_bytes())
    assert not guard(tmp_path, tmp_path)
    stitch = tmp_path / "scene_ir/stitch.rs"
    original = stitch.read_text()
    for suffix in ("", "_with_limits"):
        stitch.write_text(original + f"\nfn duplicate() {{ extract_cycles_from_open_segments_local{suffix}(); }}\n")
        assert any("AREA-STITCH" in error for error in guard(tmp_path, tmp_path))
    stitch.write_text(original)
    ps_measure = tmp_path / "scene_ir/paperspace_measure.rs"
    ps_measure.write_text(ps_measure.read_text().replace(
        "let stitched = stitch_open_segments_for_space(",
        "let stitched = extract_cycles_from_open_segments_local(",
    ))
    (tmp_path / "measure_search.rs").write_text("use i_overlay::core::fill_rule::FillRule;")
    errors = guard(tmp_path, tmp_path)
    for code in ("AREA-PATH", "AREA-STITCH", "AREA-ADAPTER"):
        assert any(code in error for error in errors), errors
