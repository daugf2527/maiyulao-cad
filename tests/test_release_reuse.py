"""Unit tests for cross-run release artifact reuse provenance and integrity gates."""
from __future__ import annotations

import json
from pathlib import Path
import re
import struct
import sys
import tarfile
import tempfile
import unittest
import zipfile

import yaml

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "scripts" / "ci"))
import release_reuse as rr  # noqa: E402


def _elf_bytes(machine: int) -> bytes:
    buf = bytearray(64)
    buf[0:4] = b"\x7fELF"
    struct.pack_into("<H", buf, 18, machine)
    return bytes(buf)


def _pe_bytes(machine: int) -> bytes:
    buf = bytearray(128)
    buf[0:2] = b"MZ"
    struct.pack_into("<I", buf, 60, 64)
    buf[64:68] = b"PE\x00\x00"
    struct.pack_into("<H", buf, 68, machine)
    return bytes(buf)


def _macho_bytes(cputype: int) -> bytes:
    return struct.pack("<II", rr.MACHO_MAGIC_64, cputype) + b"\x00" * 24


class TestReleaseReuse(unittest.TestCase):
    def test_verify_run_provenance_rejects_mismatch(self) -> None:
        base = {
            "id": 52486617627,
            "repository": {"full_name": "daugf2527/maiyulao-cad"},
            "path": ".github/workflows/release.yml",
            "head_sha": "8a98cd79d7453b8890fc4ffca322b6b803827d72",
        }
        rr.verify_run_provenance(base, "daugf2527/maiyulao-cad", base["head_sha"])
        with self.assertRaises(ValueError):
            rr.verify_run_provenance({**base, "head_sha": "000000"}, "daugf2527/maiyulao-cad", base["head_sha"])
        with self.assertRaises(ValueError):
            rr.verify_run_provenance({**base, "path": ".github/workflows/ci.yml"}, "daugf2527/maiyulao-cad", base["head_sha"])
        with self.assertRaises(ValueError):
            rr.verify_run_provenance(base, "other/fork", base["head_sha"])

    def test_plan_reuse_skips_completed_lanes_and_builds_only_missing(self) -> None:
        # Simulate run 52486617627 where all non-macos passed and macos-intel passed, only macos-arm64 missed
        arts = [
            {"name": name, "expired": False, "size_in_bytes": 1024}
            for name in (
                "bin-linux-x86_64",
                "bin-linux-aarch64",
                "bin-windows-x86_64",
                "bin-windows-x86_64-win7",
                "bin-android-aarch64",
                "wheels-ubuntu-latest-x86_64",
                "wheels-ubuntu-24.04-arm-aarch64",
                "wheels-windows-latest-x64",
                "sdist",
                "bin-darwin-x86_64",
                "wheels-macos-x86_64",
            )
        ]
        # Expired artifact must not be reused
        arts.append({"name": "bin-darwin-arm64", "expired": True, "size_in_bytes": 1024})

        plan = rr.plan_reuse(arts, skip_macos=False)
        self.assertEqual(plan["build_linux"], "false")
        self.assertEqual(plan["build_wheels"], "false")
        self.assertEqual(plan["build_windows"], "false")
        self.assertEqual(plan["build_windows_win7"], "false")
        self.assertEqual(plan["build_android"], "false")
        self.assertEqual(plan["build_sdist"], "false")
        self.assertEqual(plan["build_macos_intel"], "false")
        self.assertEqual(plan["build_wheels_macos_intel"], "false")
        self.assertEqual(plan["build_macos_arm64"], "true")
        self.assertEqual(plan["build_wheels_macos_arm64"], "true")
        self.assertEqual(json.loads(plan["linux_matrix"]), [])
        self.assertEqual(json.loads(plan["wheels_matrix"]), [])
        self.assertEqual(plan["reuse_bins"], "true")
        self.assertEqual(plan["reuse_wheels"], "true")
        self.assertEqual(plan["reuse_sdist"], "true")

        # Partial matrix: if linux-x86_64 expired, rebuild only linux-x86_64
        partial_arts = [a for a in arts if a["name"] != "bin-linux-x86_64"]
        p2 = rr.plan_reuse(partial_arts, skip_macos=True)
        self.assertEqual(p2["build_linux"], "true")
        self.assertEqual([m["asset_target"] for m in json.loads(p2["linux_matrix"])], ["linux-x86_64"])
        self.assertEqual(p2["build_macos_arm64"], "false")
        self.assertEqual(p2["build_wheels_macos_arm64"], "false")
        self.assertEqual(p2["build_macos_intel"], "false")
        self.assertEqual(p2["build_wheels_macos_intel"], "false")
        self.assertNotIn("darwin", p2["reusable_csv"])

    def test_half_lane_macos_reuse(self) -> None:
        arts = [
            {"name": "bin-darwin-arm64", "expired": False, "size_in_bytes": 1024},
            {"name": "wheels-macos-x86_64", "expired": False, "size_in_bytes": 1024},
        ]
        plan = rr.plan_reuse(arts, skip_macos=False)
        self.assertEqual(plan["build_macos_arm64"], "false")
        self.assertEqual(plan["build_wheels_macos_arm64"], "true")
        self.assertEqual(plan["build_macos_intel"], "true")
        self.assertEqual(plan["build_wheels_macos_intel"], "false")
        self.assertEqual(plan["reuse_bins"], "true")
        self.assertEqual(plan["reuse_wheels"], "true")
        self.assertEqual(plan["reusable_csv"], "bin-darwin-arm64,wheels-macos-x86_64")

    def test_stage_verified_artifacts_validates_headers_and_rejects_mismatch(self) -> None:
        tag = "v13.5.0"
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            src = root / "src"
            out = root / "out"
            # Populate valid Linux x86_64 tarball, Windows PE zip, and wheel
            (src / "bin-linux-x86_64").mkdir(parents=True)
            bin_tmp = root / "maiyulao-cad"
            bin_tmp.write_bytes(_elf_bytes(rr.ELF_X86_64))
            with tarfile.open(src / "bin-linux-x86_64" / f"maiyulao-cad-{tag}-linux-x86_64.tar.gz", "w:gz") as tf:
                tf.add(bin_tmp, arcname="./maiyulao-cad")

            (src / "bin-windows-x86_64").mkdir(parents=True)
            with zipfile.ZipFile(src / "bin-windows-x86_64" / f"maiyulao-cad-{tag}-windows-x86_64.zip", "w") as zf:
                zf.writestr("maiyulao-cad.exe", _pe_bytes(rr.PE_AMD64))

            (src / "wheels-macos-aarch64").mkdir(parents=True)
            with zipfile.ZipFile(src / "wheels-macos-aarch64" / "maiyulao_cad-13.5.0-cp38-abi3-macosx_11_0_arm64.whl", "w") as zf:
                zf.writestr("cadpeek/_rust_core.abi3.so", _macho_bytes(rr.MACHO_ARM64))

            staged = rr.stage_verified_artifacts("bin-linux-x86_64,bin-windows-x86_64,wheels-macos-aarch64", src, out, tag)
            self.assertEqual(len(staged), 3)
            self.assertTrue((out / "bins" / f"maiyulao-cad-{tag}-linux-x86_64.tar.gz").is_file())
            self.assertTrue((out / "bins" / f"maiyulao-cad-{tag}-windows-x86_64.zip").is_file())
            self.assertTrue((out / "wheels" / "maiyulao_cad-13.5.0-cp38-abi3-macosx_11_0_arm64.whl").is_file())

            # Negative: wrong ELF arch inside linux-x86_64 tarball must fail
            bin_tmp.write_bytes(_elf_bytes(rr.ELF_AARCH64))
            with tarfile.open(src / "bin-linux-x86_64" / f"maiyulao-cad-{tag}-linux-x86_64.tar.gz", "w:gz") as tf:
                tf.add(bin_tmp, arcname="./maiyulao-cad")
            with self.assertRaises(ValueError):
                rr.stage_verified_artifacts("bin-linux-x86_64", src, out, tag)

    def test_single_artifact_flat_dir_and_paginated_latest_id(self) -> None:
        slurped = [
            {"artifacts": [{"id": 10, "name": "sdist", "expired": False, "size_in_bytes": 50}]},
            {"artifacts": [{"id": 25, "name": "sdist", "expired": False, "size_in_bytes": 60}]},
        ]
        arts = rr.normalize_artifacts_payload(slurped)
        plan = rr.plan_reuse(arts, skip_macos=True)
        self.assertEqual(plan["reuse_sdist"], "true")
        self.assertEqual(plan["build_sdist"], "false")
        self.assertEqual(plan["reusable_csv"], "sdist")
        self.assertEqual(plan["reusable_artifact_ids"], "25")

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            flat_src = root / "flat_src"
            out = root / "out"
            flat_src.mkdir()
            sdist_file = flat_src / "maiyulao_cad-13.5.0.tar.gz"
            with tarfile.open(sdist_file, "w:gz") as tf:
                toml = root / "Cargo.toml"
                toml.write_text('[package]\nname = "maiyulao-cad"\n', encoding="utf-8")
                tf.add(toml, arcname="maiyulao_cad-13.5.0/Cargo.toml")
            staged = rr.stage_verified_artifacts("sdist", flat_src, out, "v13.5.0")
            self.assertEqual(len(staged), 1)
            self.assertTrue((out / "sdist" / "maiyulao_cad-13.5.0.tar.gz").is_file())

    def test_release_workflow_cross_run_reuse_wiring(self) -> None:
        wf = yaml.safe_load((REPO_ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8"))
        on_cfg = wf.get("on") or wf.get(True)
        inputs = on_cfg["workflow_dispatch"]["inputs"]
        self.assertIn("reuse_run_id", inputs)
        self.assertEqual(inputs["reuse_run_id"]["default"], "")

        jobs = wf["jobs"]
        self.assertIn("resolve-reuse", jobs)
        self.assertIn("reuse-verified-artifacts", jobs)
        self.assertEqual(jobs["resolve-reuse"]["permissions"]["actions"], "read")
        self.assertEqual(jobs["reuse-verified-artifacts"]["permissions"]["actions"], "read")
        # The planner/stager use the workflow's code, not an old target tag.
        for name in ("resolve-reuse", "reuse-verified-artifacts"):
            self.assertEqual(jobs[name]["steps"][0]["with"]["ref"], "${{ github.workflow_sha }}")
        plan = jobs["resolve-reuse"]["steps"][1]
        self.assertEqual(plan["env"]["EXPECTED_SHA"], "${{ needs.release-target.outputs.sha }}")
        self.assertIn('--sha "$EXPECTED_SHA"', plan["run"])

        for build_job in (
            "build-linux",
            "build-windows",
            "build-windows-win7",
            "build-macos-arm64",
            "build-wheels-macos-arm64",
            "build-macos-intel",
            "build-wheels-macos-intel",
            "build-android",
            "build-wheels",
            "build-sdist",
        ):
            self.assertIn("resolve-reuse", jobs[build_job]["needs"])
            self.assertIn("inputs.reuse_run_id", jobs[build_job]["if"])

        self.assertIn("reuse-verified-artifacts", jobs["publish-github-release"]["needs"])
        self.assertIn("reuse-verified-artifacts", jobs["publish-pypi"]["needs"])
        self.assertIn("inputs.reuse_run_id", jobs["reuse-macos-arm64"]["if"])

        # Fallback JSON inside matrix.include expressions must match release_reuse matrices verbatim
        for job_name, expected in (("build-linux", rr.LINUX_MATRIX), ("build-wheels", rr.WHEEL_MATRIX)):
            expr = jobs[job_name]["strategy"]["matrix"]["include"]
            m = re.search(r"\|\|\s*'([^']+)'\)\s*\}\}$", expr)
            self.assertIsNotNone(m, f"Unexpected matrix expression in {job_name}: {expr}")
            parsed = json.loads(m.group(1))
            self.assertEqual(parsed, expected)
