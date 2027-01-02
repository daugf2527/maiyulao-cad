"""Hermetic registry gate tests: run the metadata steps, not publication."""
from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess

import pytest
import yaml


REPO = "daugf2527/maiyulao-cad"
VERSION = "11.4.1"
TAG = f"v{VERSION}"
ASSET = f"maiyulao-cad-{VERSION}.mcpb"
URL = f"https://github.com/{REPO}/releases/download/{TAG}/{ASSET}"
SHA256 = hashlib.sha256(b"test release bundle").hexdigest()
OLD_URL = f"https://github.com/{REPO}/releases/download/v11.4.0/maiyulao-cad-11.4.0.mcpb"
pytestmark = pytest.mark.skipif(
    not shutil.which("bash") or not shutil.which("jq"), reason="GitHub release steps require bash and jq"
)


@pytest.fixture(scope="module")
def jobs():
    workflow = Path(__file__).resolve().parents[1] / ".github" / "workflows" / "release.yml"
    return yaml.safe_load(workflow.read_text(encoding="utf-8"))["jobs"]


def mcpb(**overrides):
    return {"registryType": "mcpb", "identifier": URL, "fileSha256": SHA256, **overrides}


def run_step(jobs, job, step_id, tmp_path, **env):
    step = next(s for s in jobs[job]["steps"] if s.get("id") == step_id)
    output = tmp_path / "github-output"
    process = subprocess.run(
        ["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", step["run"]],
        cwd=tmp_path,
        env={
            "PATH": os.environ["PATH"],
            "TAG": TAG,
            "GH_REPO": REPO,
            "GITHUB_OUTPUT": str(output),
            **env,
        },
        capture_output=True,
        text=True,
        check=False,
        timeout=10,
    )
    assert process.returncode == 0, process.stderr or process.stdout
    return output.read_text().splitlines() if output.exists() else []


@pytest.mark.parametrize(
    ("version", "packages", "release_hash", "proceed"),
    [
        pytest.param(VERSION, [mcpb()], SHA256, True, id="aligned"),
        pytest.param("11.4.2", [mcpb()], SHA256, False, id="main_moved"),
        pytest.param(VERSION, [mcpb(identifier=OLD_URL)], SHA256, False, id="stale_bundle_url"),
        pytest.param(VERSION, [mcpb(fileSha256="a" * 64)], SHA256, False, id="stale_manifest_checksum"),
        pytest.param(VERSION, [mcpb(fileSha256=None)], SHA256, False, id="missing_manifest_checksum"),
        pytest.param(VERSION, [mcpb(identifier=URL.replace(REPO, "other/fork"))], SHA256, False, id="wrong_repo"),
        pytest.param(VERSION, [{"registryType": "npm"}], SHA256, False, id="missing_bundle"),
        pytest.param(VERSION, [mcpb()], "", False, id="missing_release_checksum"),
        pytest.param(VERSION, [mcpb()], "unknown", False, id="malformed_release_checksum"),
        pytest.param(VERSION, [{"registryType": "npm"}, mcpb(fileSha256=SHA256.upper())], SHA256, True,
                     id="other_package_with_aligned_bundle"),
        pytest.param(VERSION, [mcpb(), mcpb(identifier=OLD_URL)], SHA256, False, id="additional_stale_bundle"),
    ],
)
def test_registry_gate_checks_published_bundle(jobs, tmp_path, version, packages, release_hash, proceed):
    (tmp_path / "server.json").write_text(json.dumps({"version": version, "packages": packages}))
    result = run_step(jobs, "publish-mcp-registry", "gate", tmp_path, BUNDLE_SHA256=release_hash)
    assert result == [f"proceed={str(proceed).lower()}"]


def test_registry_gate_skips_malformed_manifest(jobs, tmp_path):
    (tmp_path / "server.json").write_text("{")
    assert run_step(jobs, "publish-mcp-registry", "gate", tmp_path, BUNDLE_SHA256=SHA256) == ["proceed=false"]


@pytest.mark.parametrize(
    ("sums", "expected"),
    [
        pytest.param(f"{SHA256.upper()}  {ASSET}\n", [f"sha256={SHA256}"], id="normalized_bundle_checksum"),
        pytest.param(f"{SHA256} *{ASSET}\n", [f"sha256={SHA256}"], id="binary_checksum_format"),
        pytest.param(f"{SHA256}  different.mcpb\n", [], id="missing_bundle_row"),
        pytest.param(f"not-a-checksum  {ASSET}\n", [], id="malformed_bundle_row"),
        pytest.param(f"{SHA256}  {ASSET}\n{SHA256}  {ASSET}\n", [], id="duplicate_bundle_row"),
    ],
)
def test_sync_back_exports_published_bundle_checksum(jobs, tmp_path, sums, expected):
    (tmp_path / "SHA256SUMS.txt").write_text(sums)
    assert run_step(jobs, "sync-back", "bundle", tmp_path) == expected
    assert not (tmp_path / "SHA256SUMS.txt").exists()
    assert jobs["sync-back"]["outputs"]["bundle_sha256"] == "${{ steps.bundle.outputs.sha256 }}"
    gate = next(s for s in jobs["publish-mcp-registry"]["steps"] if s.get("id") == "gate")
    assert gate["env"]["BUNDLE_SHA256"] == "${{ needs.sync-back.outputs.bundle_sha256 }}"


def test_macos_runner_pool_split_and_arm64_reuse_macho_gate(jobs, tmp_path):
    import struct
    import tarfile
    import zipfile

    arm_runner = jobs["build-macos-arm64"]["runs-on"]
    assert arm_runner in {"macos-26", "macos-15", "${{ inputs.macos_arm64_runner || 'macos-26' }}"}
    assert jobs["build-wheels-macos-arm64"]["runs-on"] == arm_runner
    assert jobs["build-macos-intel"]["runs-on"] == "macos-15-intel"
    assert jobs["build-wheels-macos-intel"]["runs-on"] == "macos-15-intel"
    assert arm_runner != jobs["build-macos-intel"]["runs-on"]
    # CLI and wheel jobs must run in parallel without serial coupling
    for cli_job, wheel_job in (
        ("build-macos-arm64", "build-wheels-macos-arm64"),
        ("build-macos-intel", "build-wheels-macos-intel"),
    ):
        assert wheel_job not in jobs[cli_job]["needs"]
        assert cli_job not in jobs[wheel_job]["needs"]
    workflow = yaml.safe_load((Path(__file__).resolve().parents[1] / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8"))
    on_cfg = workflow.get("on") or workflow.get(True)
    arm_input = on_cfg["workflow_dispatch"]["inputs"]["macos_arm64_runner"]
    assert arm_input["default"] == "macos-26"
    assert "macos-15-intel" not in arm_input["options"]
    verify_step = next(
        s for s in jobs["reuse-macos-arm64"]["steps"]
        if s.get("name", "").startswith("Verify reused darwin-arm64")
    )

    (tmp_path / "reused-bin-arm64").mkdir()
    (tmp_path / "reused-wheel-arm64").mkdir()
    arm64_hdr = struct.pack("<II", 0xFEEDFACF, 0x0100000C) + b"\x00" * 24
    bin_file = tmp_path / "maiyulao-cad"
    bin_file.write_bytes(arm64_hdr)
    tar_path = tmp_path / "reused-bin-arm64" / f"maiyulao-cad-{TAG}-darwin-arm64.tar.gz"
    with tarfile.open(tar_path, "w:gz") as tf:
        tf.add(bin_file, arcname="./maiyulao-cad")
    whl_path = tmp_path / "reused-wheel-arm64" / f"maiyulao_cad-{VERSION}-cp38-abi3-macosx_11_0_arm64.whl"
    with zipfile.ZipFile(whl_path, "w") as zf:
        zf.writestr("cadpeek/_rust_core.abi3.so", arm64_hdr)

    ok = subprocess.run(
        ["bash", "--noprofile", "--norc", "-euo", "pipefail", "-c", verify_step["run"]],
        cwd=tmp_path,
        env={"PATH": os.environ["PATH"], "TAG": TAG},
        capture_output=True,
        text=True,
        check=False,
        timeout=10,
    )
    assert ok.returncode == 0, ok.stderr
    assert "[REUSE-OK]" in ok.stdout

    # Negative case: reject an x86_64 Mach-O disguised inside the arm64 wheel
    x64_hdr = struct.pack("<II", 0xFEEDFACF, 0x01000007) + b"\x00" * 24
    with zipfile.ZipFile(whl_path, "w") as zf:
        zf.writestr("cadpeek/_rust_core.abi3.so", x64_hdr)
    bad = subprocess.run(
        ["bash", "--noprofile", "--norc", "-euo", "pipefail", "-c", verify_step["run"]],
        cwd=tmp_path,
        env={"PATH": os.environ["PATH"], "TAG": TAG},
        capture_output=True,
        text=True,
        check=False,
        timeout=10,
    )
    assert bad.returncode != 0
    assert "Unexpected wheel Mach-O header" in bad.stderr
