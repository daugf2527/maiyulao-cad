#!/usr/bin/env python3
"""Cross-run artifact reuse provenance planner and binary integrity gate for `release.yml`."""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import shutil
import struct
import tarfile
import zipfile

LINUX_MATRIX: list[dict[str, str]] = [
    {"os": "ubuntu-latest", "rust_target": "x86_64-unknown-linux-gnu", "asset_target": "linux-x86_64"},
    {"os": "ubuntu-24.04-arm", "rust_target": "aarch64-unknown-linux-gnu", "asset_target": "linux-aarch64"},
]

WHEEL_MATRIX: list[dict[str, str]] = [
    {"os": "ubuntu-latest", "target": "x86_64", "manylinux": "2_28", "py": "python3.12"},
    {"os": "ubuntu-24.04-arm", "target": "aarch64", "manylinux": "2_28", "py": "python3.12"},
    {"os": "windows-latest", "target": "x64", "manylinux": "", "py": "python"},
]

ELF_X86_64 = 0x003E
ELF_AARCH64 = 0x00B7
PE_AMD64 = 0x8664
MACHO_MAGIC_64 = 0xFEEDFACF
MACHO_ARM64 = 0x0100000C
MACHO_X86_64 = 0x01000007


@dataclass(frozen=True)
class ArtifactSpec:
    kind: str  # "bin" | "wheel" | "sdist"
    group: str
    arch: str  # "elf-x86_64" | "elf-aarch64" | "pe-amd64" | "macho-arm64" | "macho-x86_64" | "source"
    archive_type: str  # "tar.gz" | "zip" | "whl"
    target_suffix: str = ""
    bin_name: str = "maiyulao-cad"
    wheel_tag: str = ""


ARTIFACT_SPECS: dict[str, ArtifactSpec] = {
    "bin-linux-x86_64": ArtifactSpec("bin", "bins", "elf-x86_64", "tar.gz", "linux-x86_64", "maiyulao-cad"),
    "bin-linux-aarch64": ArtifactSpec("bin", "bins", "elf-aarch64", "tar.gz", "linux-aarch64", "maiyulao-cad"),
    "bin-windows-x86_64": ArtifactSpec("bin", "bins", "pe-amd64", "zip", "windows-x86_64", "maiyulao-cad.exe"),
    "bin-windows-x86_64-win7": ArtifactSpec("bin", "bins", "pe-amd64", "zip", "windows-x86_64-win7", "maiyulao-cad.exe"),
    "bin-android-aarch64": ArtifactSpec("bin", "bins", "elf-aarch64", "tar.gz", "android-aarch64", "maiyulao-cad"),
    "bin-darwin-arm64": ArtifactSpec("bin", "bins", "macho-arm64", "tar.gz", "darwin-arm64", "maiyulao-cad"),
    "bin-darwin-x86_64": ArtifactSpec("bin", "bins", "macho-x86_64", "tar.gz", "darwin-x86_64", "maiyulao-cad"),
    "wheels-ubuntu-latest-x86_64": ArtifactSpec("wheel", "wheels", "elf-x86_64", "whl", wheel_tag="x86_64"),
    "wheels-ubuntu-24.04-arm-aarch64": ArtifactSpec("wheel", "wheels", "elf-aarch64", "whl", wheel_tag="aarch64"),
    "wheels-windows-latest-x64": ArtifactSpec("wheel", "wheels", "pe-amd64", "whl", wheel_tag="win_amd64"),
    "wheels-macos-aarch64": ArtifactSpec("wheel", "wheels", "macho-arm64", "whl", wheel_tag="arm64"),
    "wheels-macos-x86_64": ArtifactSpec("wheel", "wheels", "macho-x86_64", "whl", wheel_tag="x86_64"),
    "sdist": ArtifactSpec("sdist", "sdist", "source", "tar.gz"),
}


def verify_run_provenance(run_meta: dict, expected_repo: str, expected_sha: str) -> None:
    """Reject source workflow runs from another repository, workflow file, or commit SHA."""
    actual_repo = (run_meta.get("repository") or {}).get("full_name")
    actual_path = run_meta.get("path")
    actual_sha = run_meta.get("head_sha")
    run_id = run_meta.get("id")
    if actual_repo != expected_repo:
        raise ValueError(f"Run {run_id} repo {actual_repo!r} != expected {expected_repo!r}")
    if actual_path != ".github/workflows/release.yml":
        raise ValueError(f"Run {run_id} workflow {actual_path!r} != '.github/workflows/release.yml'")
    if not expected_sha or actual_sha != expected_sha:
        raise ValueError(f"Run {run_id} head_sha {actual_sha!r} != tag commit {expected_sha!r}")


def normalize_artifacts_payload(payload: object) -> list[dict]:
    """Flatten single-page `{artifacts: [...]}` or `--paginate --slurp` responses into artifact dicts."""
    if isinstance(payload, dict):
        items = payload.get("artifacts", [])
        return items if isinstance(items, list) else []
    if isinstance(payload, list):
        flattened: list[dict] = []
        for entry in payload:
            if isinstance(entry, dict) and "artifacts" in entry and isinstance(entry["artifacts"], list):
                flattened.extend(entry["artifacts"])
            elif isinstance(entry, dict):
                flattened.append(entry)
        return flattened
    return []


def pep440_prefix(tag: str) -> str:
    """Convert tag `v13.5.0` or `v13.5.0-rc.1` into PEP 440 wheel/sdist version prefix."""
    ver = tag.removeprefix("v")
    ver = re.sub(r"[-.]?(alpha|a)\.?(\d+)", r"a\2", ver)
    ver = re.sub(r"[-.]?(beta|b)\.?(\d+)", r"b\2", ver)
    ver = re.sub(r"[-.]?rc\.?(\d+)", r"rc\1", ver)
    return ver


def plan_reuse(artifacts: list[dict], *, skip_macos: bool = False) -> dict[str, str]:
    """Compute reusable artifacts and remaining missing platform matrices from source run metadata."""
    valid_by_name: dict[str, dict] = {}
    for a in artifacts:
        name = a.get("name")
        if (
            isinstance(name, str)
            and name in ARTIFACT_SPECS
            and not a.get("expired", False)
            and int(a.get("size_in_bytes", 0)) > 0
        ):
            prev = valid_by_name.get(name)
            if prev is None or int(a.get("id", 0)) > int(prev.get("id", 0)):
                valid_by_name[name] = a
    valid = set(valid_by_name)

    missing_linux = [m for m in LINUX_MATRIX if f"bin-{m['asset_target']}" not in valid]
    missing_wheels = [m for m in WHEEL_MATRIX if f"wheels-{m['os']}-{m['target']}" not in valid]

    build_windows = "bin-windows-x86_64" not in valid
    build_windows_win7 = "bin-windows-x86_64-win7" not in valid
    build_android = "bin-android-aarch64" not in valid
    build_sdist = "sdist" not in valid

    has_bin_macos_arm = (not skip_macos) and ("bin-darwin-arm64" in valid)
    has_wheel_macos_arm = (not skip_macos) and ("wheels-macos-aarch64" in valid)
    has_bin_macos_intel = (not skip_macos) and ("bin-darwin-x86_64" in valid)
    has_wheel_macos_intel = (not skip_macos) and ("wheels-macos-x86_64" in valid)

    reusable: list[str] = []
    for m in LINUX_MATRIX:
        name = f"bin-{m['asset_target']}"
        if name in valid:
            reusable.append(name)
    for m in WHEEL_MATRIX:
        name = f"wheels-{m['os']}-{m['target']}"
        if name in valid:
            reusable.append(name)
    for name in ("bin-windows-x86_64", "bin-windows-x86_64-win7", "bin-android-aarch64", "sdist"):
        if name in valid:
            reusable.append(name)
    if has_bin_macos_arm:
        reusable.append("bin-darwin-arm64")
    if has_wheel_macos_arm:
        reusable.append("wheels-macos-aarch64")
    if has_bin_macos_intel:
        reusable.append("bin-darwin-x86_64")
    if has_wheel_macos_intel:
        reusable.append("wheels-macos-x86_64")

    reusable_ids = [
        str(valid_by_name[name]["id"])
        for name in reusable
        if "id" in valid_by_name[name]
    ]

    return {
        "linux_matrix": json.dumps(missing_linux, separators=(",", ":")),
        "wheels_matrix": json.dumps(missing_wheels, separators=(",", ":")),
        "build_linux": str(len(missing_linux) > 0).lower(),
        "build_wheels": str(len(missing_wheels) > 0).lower(),
        "build_windows": str(build_windows).lower(),
        "build_windows_win7": str(build_windows_win7).lower(),
        "build_android": str(build_android).lower(),
        "build_sdist": str(build_sdist).lower(),
        "build_macos_arm64": str((not skip_macos) and (not has_bin_macos_arm)).lower(),
        "build_wheels_macos_arm64": str((not skip_macos) and (not has_wheel_macos_arm)).lower(),
        "build_macos_intel": str((not skip_macos) and (not has_bin_macos_intel)).lower(),
        "build_wheels_macos_intel": str((not skip_macos) and (not has_wheel_macos_intel)).lower(),
        "reuse_sdist": str(not build_sdist).lower(),
        "reuse_wheels": str(
            len(missing_wheels) < len(WHEEL_MATRIX) or has_wheel_macos_arm or has_wheel_macos_intel
        ).lower(),
        "reuse_bins": str(
            any(n.startswith("bin-") for n in reusable)
        ).lower(),
        "reusable_csv": ",".join(reusable),
        "reusable_artifact_ids": ",".join(reusable_ids),
    }


def _check_binary_header(header: bytes, arch: str, label: str) -> None:
    if arch.startswith("elf-"):
        if len(header) < 20 or header[:4] != b"\x7fELF":
            raise ValueError(f"Expected ELF binary in {label}")
        (machine,) = struct.unpack_from("<H", header, 18)
        want = ELF_X86_64 if arch == "elf-x86_64" else ELF_AARCH64
        if machine != want:
            raise ValueError(f"Unexpected ELF machine {hex(machine)} in {label}, expected {hex(want)}")
    elif arch == "pe-amd64":
        if len(header) < 64 or header[:2] != b"MZ":
            raise ValueError(f"Expected PE MZ header in {label}")
        (pe_off,) = struct.unpack_from("<I", header, 60)
        if pe_off + 6 > len(header) or header[pe_off : pe_off + 4] != b"PE\x00\x00":
            raise ValueError(f"Invalid PE signature in {label}")
        (machine,) = struct.unpack_from("<H", header, pe_off + 4)
        if machine != PE_AMD64:
            raise ValueError(f"Unexpected PE machine {hex(machine)} in {label}")
    elif arch.startswith("macho-"):
        if len(header) < 8:
            raise ValueError(f"Truncated Mach-O header in {label}")
        magic, cputype = struct.unpack_from("<II", header, 0)
        want = MACHO_ARM64 if arch == "macho-arm64" else MACHO_X86_64
        if (magic, cputype) != (MACHO_MAGIC_64, want):
            raise ValueError(f"Unexpected Mach-O header {(hex(magic), hex(cputype))} in {label}")


def _verify_single_artifact(artifact_dir: Path, spec: ArtifactSpec, tag: str) -> Path:
    if spec.kind == "bin":
        expected = f"maiyulao-cad-{tag}-{spec.target_suffix}.{spec.archive_type}"
        matches = list(artifact_dir.glob(expected))
        if len(matches) != 1:
            raise ValueError(f"Expected {expected} in {artifact_dir}, found {[p.name for p in artifact_dir.iterdir()]}")
        archive = matches[0]
        if spec.archive_type == "tar.gz":
            with tarfile.open(archive, "r:gz") as tf:
                bins = [m for m in tf.getmembers() if m.isfile() and Path(m.name).name == spec.bin_name]
                if len(bins) != 1:
                    raise ValueError(f"Expected 1 {spec.bin_name} inside {archive.name}, found {len(bins)}")
                hdr = tf.extractfile(bins[0]).read(512)
                _check_binary_header(hdr, spec.arch, archive.name)
        else:
            with zipfile.ZipFile(archive, "r") as zf:
                bad = zf.testzip()
                if bad is not None:
                    raise ValueError(f"Corrupt ZIP entry {bad} in {archive.name}")
                bins = [n for n in zf.namelist() if Path(n).name == spec.bin_name]
                if len(bins) != 1:
                    raise ValueError(f"Expected 1 {spec.bin_name} inside {archive.name}, found {len(bins)}")
                _check_binary_header(zf.read(bins[0])[:512], spec.arch, archive.name)
        return archive

    pver = pep440_prefix(tag)
    if spec.kind == "wheel":
        matches = list(artifact_dir.glob(f"maiyulao_cad-{pver}-*{spec.wheel_tag}.whl"))
        if len(matches) != 1:
            raise ValueError(f"Expected 1 wheel matching {pver} ({spec.wheel_tag}) in {artifact_dir}")
        whl = matches[0]
        with zipfile.ZipFile(whl, "r") as zf:
            bad = zf.testzip()
            if bad is not None:
                raise ValueError(f"Corrupt wheel entry {bad} in {whl.name}")
            exts = [n for n in zf.namelist() if Path(n).name.startswith("_rust_core") and n.endswith((".so", ".pyd"))]
            if len(exts) != 1:
                raise ValueError(f"Expected 1 native extension in {whl.name}, found {exts}")
            _check_binary_header(zf.read(exts[0])[:512], spec.arch, whl.name)
        return whl

    matches = list(artifact_dir.glob(f"maiyulao_cad-{pver}.tar.gz"))
    if len(matches) != 1:
        raise ValueError(f"Expected 1 sdist matching {pver} in {artifact_dir}")
    sdist = matches[0]
    with tarfile.open(sdist, "r:gz") as tf:
        names = [m.name for m in tf.getmembers()]
        if not any(n.endswith(("/Cargo.toml", "pyproject.toml")) for n in names):
            raise ValueError(f"Unexpected sdist layout in {sdist.name}")
    return sdist


def stage_verified_artifacts(reusable_csv: str, src_root: Path, out_root: Path, tag: str) -> list[Path]:
    """Verify every reused artifact directory and copy valid files into typed upload directories."""
    names = [n.strip() for n in reusable_csv.split(",") if n.strip()]
    for sub in ("bins", "wheels", "sdist"):
        target = out_root / sub
        if target.exists():
            shutil.rmtree(target)
        target.mkdir(parents=True, exist_ok=True)
    staged: list[Path] = []
    for name in names:
        spec = ARTIFACT_SPECS.get(name)
        if spec is None:
            raise ValueError(f"Unsupported artifact name {name!r}")
        art_dir = src_root / name
        if not art_dir.is_dir():
            # actions/download-artifact places single-artifact downloads directly into `path`
            if len(names) == 1 and src_root.is_dir():
                art_dir = src_root
            else:
                raise ValueError(f"Missing downloaded artifact directory {art_dir}")
        verified = _verify_single_artifact(art_dir, spec, tag)
        dest = out_root / spec.group / verified.name
        shutil.copy2(verified, dest)
        staged.append(dest)
        print(f"[REUSE-OK] {name} -> {verified.name}")
    return staged


def _write_outputs(outputs: dict[str, str]) -> None:
    out_file = os.environ.get("GITHUB_OUTPUT")
    if out_file:
        with open(out_file, "a", encoding="utf-8") as fh:
            for k, v in outputs.items():
                fh.write(f"{k}={v}\n")
    else:
        print(json.dumps(outputs, indent=2))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_plan = sub.add_parser("plan", help="Verify source run provenance and emit matrix/reuse outputs")
    p_plan.add_argument("--run-meta", type=Path, required=True)
    p_plan.add_argument("--artifacts", type=Path, required=True)
    p_plan.add_argument("--repo", required=True)
    p_plan.add_argument("--sha", required=True)
    p_plan.add_argument("--skip-macos", action="store_true")

    p_stage = sub.add_parser("stage", help="Verify downloaded artifacts and stage them for re-upload")
    p_stage.add_argument("--reusable", required=True)
    p_stage.add_argument("--src", type=Path, required=True)
    p_stage.add_argument("--out", type=Path, required=True)
    p_stage.add_argument("--tag", required=True)

    args = parser.parse_args()
    if args.cmd == "plan":
        meta = json.loads(args.run_meta.read_text(encoding="utf-8"))
        verify_run_provenance(meta, args.repo, args.sha)
        raw_arts = json.loads(args.artifacts.read_text(encoding="utf-8"))
        arts = normalize_artifacts_payload(raw_arts)
        _write_outputs(plan_reuse(arts, skip_macos=args.skip_macos))
        return 0

    stage_verified_artifacts(args.reusable, args.src, args.out, args.tag)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
