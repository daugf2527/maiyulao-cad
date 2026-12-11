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


def test_p1_architecture_boundary_traits_wallclock_and_binary_size_gate():
    cp = subprocess.run(
        [
            sys.executable,
            str(ROOT / "scripts/ci/verify_architecture_gates.py"),
            "--phase",
            "p1",
            "--check-binary",
        ],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    assert cp.returncode == 0, f"P1 architecture gate failed:\n{cp.stdout}\n{cp.stderr}"
