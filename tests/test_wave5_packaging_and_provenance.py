"""Wave 5 regression gates for packaging, release/CI hardening, docs verifiability, and fixture provenance (#30, #36, #37, #38, #40)."""
from __future__ import annotations

from functools import partial
import hashlib
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import os
import re
import shutil
import ssl
import subprocess
import sys
import tarfile
import threading
from pathlib import Path

import pytest
import yaml

REPO_ROOT = Path(__file__).resolve().parents[1]
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")

ALLOWED_FIXTURE_LICENSES = {
    "MIT",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "Apache-2.0",
    "ISC",
    "CC0-1.0",
    "X11",
    "LicenseRef-mlightcad-Public-Test-Data",
    "LicenseRef-Autodesk-Public-Sample",
}

FORBIDDEN_LICENSE_TOKENS = ("GPL", "LGPL", "AGPL", "LIBREDWG", "CC-BY-SA", "UNLICENSED")


def _parse_markdown_provenance_table(md_path: Path) -> dict[str, dict[str, str]]:
    rows: dict[str, dict[str, str]] = {}
    for raw_line in md_path.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line.startswith("| `"):
            continue
        cells = [c.strip() for c in line.strip("|").split("|")]
        if len(cells) < 6:
            continue
        rel_path = cells[0].strip("`")
        size_str = cells[1].strip("`")
        fmt = cells[2].strip("`")
        lic = cells[3].strip("`")
        sha = cells[4].strip("`").lower()
        source = cells[5]
        assert rel_path not in rows, f"Duplicate provenance entry for {rel_path} in {md_path}"
        rows[rel_path] = {
            "bytes": size_str,
            "format": fmt,
            "license": lic,
            "sha256": sha,
            "source": source,
        }
    return rows


def test_all_tracked_fixtures_have_verified_sha256_and_permissive_provenance() -> None:
    """Issue #38: every tracked CAD/data fixture under tests/fixtures/ must match PROVENANCE.md."""
    prov_path = REPO_ROOT / "tests" / "fixtures" / "PROVENANCE.md"
    pub_prov_path = REPO_ROOT / "tests" / "fixtures" / "public_dwgs" / "PROVENANCE.md"
    assert prov_path.is_file(), "Missing tests/fixtures/PROVENANCE.md"
    assert pub_prov_path.is_file(), "Missing tests/fixtures/public_dwgs/PROVENANCE.md"

    master_rows = _parse_markdown_provenance_table(prov_path)
    pub_rows = _parse_markdown_provenance_table(pub_prov_path)
    assert len(master_rows) >= 29

    tracked = subprocess.check_output(
        ["git", "ls-files", "tests/fixtures"],
        cwd=REPO_ROOT,
        text=True,
    ).splitlines()
    assert tracked, "git ls-files tests/fixtures returned empty list"

    doc_basenames = {"PROVENANCE.md", "THIRD_PARTY_NOTICES.md", "README.md"}
    cad_count = 0
    for rel in tracked:
        p = REPO_ROOT / rel
        if p.name in doc_basenames:
            continue
        assert rel in master_rows, (
            f"Tracked fixture {rel} is missing from tests/fixtures/PROVENANCE.md"
        )
        entry = master_rows[rel]
        assert HEX64_RE.match(entry["sha256"]), f"Invalid SHA-256 for {rel}: {entry['sha256']!r}"
        data = p.read_bytes()
        actual_sha = hashlib.sha256(data).hexdigest()
        assert actual_sha == entry["sha256"], (
            f"SHA-256 mismatch for {rel}: PROVENANCE.md={entry['sha256']} vs disk={actual_sha}"
        )
        assert int(entry["bytes"]) == len(data), (
            f"Byte size mismatch for {rel}: PROVENANCE.md={entry['bytes']} vs disk={len(data)}"
        )
        assert entry["license"] in ALLOWED_FIXTURE_LICENSES, (
            f"Unapproved fixture license {entry['license']!r} on {rel}"
        )
        upper_blob = (entry["license"] + " " + entry["source"]).upper()
        for bad in FORBIDDEN_LICENSE_TOKENS:
            assert bad not in upper_blob, f"Forbidden copyleft/GPL token {bad!r} in provenance for {rel}"
        assert len(entry["source"]) >= 12, f"Missing upstream/generator evidence for {rel}"
        if p.suffix.lower() in {".dwg", ".dxf"}:
            cad_count += 1

        if rel.startswith("tests/fixtures/public_dwgs/") and p.suffix.lower() == ".dwg":
            sub_rel = rel.removeprefix("tests/fixtures/public_dwgs/")
            assert sub_rel in pub_rows, f"{sub_rel} missing from public_dwgs/PROVENANCE.md"
            assert pub_rows[sub_rel]["sha256"] == actual_sha
            assert pub_rows[sub_rel]["license"] == entry["license"]

    assert cad_count >= 28

    # Verify tests/fixtures/ is never bundled into npm or Python packages
    pkg_json = json.loads((REPO_ROOT / "package.json").read_text(encoding="utf-8"))
    for item in pkg_json.get("files", []):
        assert not item.startswith("tests"), f"package.json files must not bundle tests: {item}"
    pyproject_text = (REPO_ROOT / "pyproject.toml").read_text(encoding="utf-8")
    assert "tests/fixtures" not in pyproject_text


def test_workflow_least_privilege_permissions_and_checksum_publication() -> None:
    """Issue #36: workflow-level permissions must be read-only; release & CI downloads must verify SHA-256."""
    wf_dir = REPO_ROOT / ".github" / "workflows"
    allowed_write_jobs = {
        "release.yml": {
            "publish-github-release": {"contents": "write"},
            "publish-recovered-arm": {"contents": "write", "id-token": "write"},
            "publish-pypi": {"contents": "read", "id-token": "write"},
            "publish-recovered-python": {"contents": "read", "id-token": "write"},
            "sync-back": {"contents": "write"},
            "publish-mcp-registry": {"contents": "read", "id-token": "write"},
        },
        "mcp-registry.yml": {
            "publish-mcp-registry": {"contents": "read", "id-token": "write"},
        },
        "docker-publish.yml": {
            "build": {"contents": "read", "packages": "write"},
            "merge": {"contents": "read", "packages": "write"},
        },
        "ci.yml": {},
        "nightly.yml": {},
    }

    for wf_name, job_allow in allowed_write_jobs.items():
        wf_path = wf_dir / wf_name
        data = yaml.safe_load(wf_path.read_text(encoding="utf-8"))
        assert data.get("permissions") == {"contents": "read"}, (
            f"{wf_name} top-level permissions must be strictly {{'contents': 'read'}}, got {data.get('permissions')}"
        )
        for job_id, job_cfg in (data.get("jobs") or {}).items():
            perms = job_cfg.get("permissions")
            if perms is None:
                continue
            if job_id in job_allow:
                assert perms == job_allow[job_id], (
                    f"{wf_name}:{job_id} unexpected permissions {perms}, expected {job_allow[job_id]}"
                )
            else:
                assert perms == {"contents": "read"}, (
                    f"{wf_name}:{job_id} should not request elevated permissions: {perms}"
                )

    release_txt = (wf_dir / "release.yml").read_text(encoding="utf-8")
    assert "### SHA-256 Checksums" in release_txt
    assert ">> ../release-notes.md" in release_txt
    assert "npm/scripts/SHA256SUMS.txt" in release_txt

    mcp_reg_txt = (wf_dir / "mcp-registry.yml").read_text(encoding="utf-8")
    assert "sha256sum -c -" in mcp_reg_txt
    assert "6755b59d59dd0504b130b5d77bbbd7f21ba00f403d6cad035d478b64548a5bad" in mcp_reg_txt

    nightly_txt = (wf_dir / "nightly.yml").read_text(encoding="utf-8")
    assert "ODA_APPIMAGE_SHA256" in nightly_txt
    assert "sha256sum -c -" in nightly_txt


def test_win7_target_synced_across_all_installers_and_sync_versions(tmp_path: Path) -> None:
    """Issue #36 & #40: windows-x86_64-win7.zip must be verified across install.sh, install.ps1, postinstall.js, and sync_versions.py."""
    res = subprocess.run(
        [sys.executable, str(REPO_ROOT / "scripts" / "ci" / "sync_versions.py"), "--check"],
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr

    win7_asset = "maiyulao-cad-v11.3.1-windows-x86_64-win7.zip"
    win7_sha = "4db83234677c64b569a3f7bc1304c23bd2a687b928e5266c4a105286ac0a03dc"
    for rel in ("install.sh", "install.ps1", "npm/scripts/postinstall.js"):
        content = (REPO_ROOT / rel).read_text(encoding="utf-8")
        assert win7_asset in content, f"{rel} missing {win7_asset}"
        assert win7_sha in content, f"{rel} missing pinned SHA-256 for {win7_asset}"

    # Verify future --bump and --sync-release-sha256 compatibility on a sandboxed repo copy
    sandbox = tmp_path / "repo"
    for rel in (
        "scripts/ci/sync_versions.py",
        "Formula/maiyulao-cad.rb",
        "install.sh",
        "install.ps1",
        "npm/scripts/postinstall.js",
        "pyproject.toml",
        "package.json",
        "server.json",
        "gemini-extension.json",
        ".claude-plugin/plugin.json",
        ".claude-plugin/marketplace.json",
        ".codex-plugin/plugin.json",
        ".cursor-plugin/plugin.json",
        "rust/cadpeek_rs/Cargo.toml",
        "rust/crates/cad-kernel/Cargo.toml",
        "rust/crates/cad-plugin-api/Cargo.toml",
        "rust/crates/cad-enablers/Cargo.toml",
        "rust/crates/cad-standards/Cargo.toml",
        "rust/crates/cad-sidecar/Cargo.toml",
    ):
        dst = sandbox / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(REPO_ROOT / rel, dst)

    bump_res = subprocess.run(
        [sys.executable, str(sandbox / "scripts" / "ci" / "sync_versions.py"), "--bump", "99.99.99"],
        cwd=sandbox,
        capture_output=True,
        text=True,
        check=False,
    )
    assert bump_res.returncode == 0, bump_res.stderr

    targets_7 = [
        ("android-aarch64", "tar.gz"),
        ("darwin-arm64", "tar.gz"),
        ("darwin-x86_64", "tar.gz"),
        ("linux-aarch64", "tar.gz"),
        ("linux-x86_64", "tar.gz"),
        ("windows-x86_64", "zip"),
        ("windows-x86_64-win7", "zip"),
    ]
    sums_lines = []
    for idx, (t, ext) in enumerate(targets_7, 1):
        digest = f"{idx:064x}"
        sums_lines.append(f"{digest}  maiyulao-cad-v99.99.99-{t}.{ext}")
    sums_lines.append(f"{'a' * 64}  maiyulao-cad-99.99.99.mcpb")
    sums_file = tmp_path / "SHA256SUMS.txt"
    sums_file.write_text("\n".join(sums_lines) + "\n", encoding="utf-8")

    sync_res = subprocess.run(
        [
            sys.executable,
            str(sandbox / "scripts" / "ci" / "sync_versions.py"),
            "--sync-release-sha256",
            str(sums_file),
            "--version",
            "99.99.99",
        ],
        cwd=sandbox,
        capture_output=True,
        text=True,
        check=False,
    )
    assert sync_res.returncode == 0, sync_res.stderr

    tag_res = subprocess.run(
        [
            sys.executable,
            str(sandbox / "scripts" / "ci" / "sync_versions.py"),
            "--check",
            "--require-tag-match",
        ],
        cwd=sandbox,
        capture_output=True,
        text=True,
        check=False,
    )
    assert tag_res.returncode == 0, tag_res.stderr


@pytest.mark.skipif(os.name == "nt", reason="POSIX sh installer test")
def test_install_sh_rejects_tampered_binary_and_accepts_verified_archive(tmp_path: Path) -> None:
    """Issue #36: install.sh must refuse tampered binaries on both builtin-pin and remote SHA256SUMS paths."""
    serve_dir = tmp_path / "mirror"
    serve_dir.mkdir()
    install_dir = tmp_path / "local bin"
    curl_home = tmp_path / "home"
    curl_home.mkdir()

    uname_s = subprocess.check_output(["uname", "-s"], text=True).strip()
    uname_m = subprocess.check_output(["uname", "-m"], text=True).strip()
    os_tag = "linux" if uname_s == "Linux" else "darwin"
    if uname_m in ("x86_64", "amd64"):
        arch_tag = "x86_64"
    elif uname_m in ("aarch64", "arm64"):
        arch_tag = "arm64" if os_tag == "darwin" else "aarch64"
    else:
        pytest.skip(f"Unsupported host arch for install.sh test: {uname_m}")

    key_path = tmp_path / "key.pem"
    cert_path = tmp_path / "cert.pem"
    subprocess.run(
        [
            "openssl",
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            str(key_path),
            "-out",
            str(cert_path),
            "-days",
            "1",
            "-subj",
            "/CN=127.0.0.1",
            "-addext",
            "subjectAltName=IP:127.0.0.1",
        ],
        check=True,
        capture_output=True,
    )
    (curl_home / ".curlrc").write_text(f'cacert = "{cert_path}"\n', encoding="utf-8")

    class QuietHandler(SimpleHTTPRequestHandler):
        def log_message(self, format: str, *args: object) -> None:
            pass

    handler = partial(QuietHandler, directory=str(serve_dir))
    httpd = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(certfile=str(cert_path), keyfile=str(key_path))
    httpd.socket = ctx.wrap_socket(httpd.socket, server_side=True)
    port = httpd.server_address[1]
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()

    try:
        base_url = f"https://127.0.0.1:{port}"
        # 1. Tampered archive for pinned v11.3.1 must fail closed before extracting
        pinned_asset = f"maiyulao-cad-v11.3.1-{os_tag}-{arch_tag}.tar.gz"
        (serve_dir / pinned_asset).write_bytes(b"TAMPERED_ARCHIVE_BYTES")
        bad_env = {
            **os.environ,
            "HOME": str(curl_home),
            "CURL_CA_BUNDLE": str(cert_path),
            "NO_PROXY": "127.0.0.1,localhost",
            "no_proxy": "127.0.0.1,localhost",
            "TERMUX_VERSION": "",
            "MAIYULAO_SKIP_VERIFY": "0",
            "MAIYULAO_CAD_VERSION": "v11.3.1",
            "MAIYULAO_CAD_INSTALL_DIR": str(install_dir),
            "MAIYULAO_CAD_DOWNLOAD_BASE": base_url,
        }
        bad_res = subprocess.run(
            ["sh", str(REPO_ROOT / "install.sh")],
            capture_output=True,
            text=True,
            env=bad_env,
            check=False,
        )
        assert bad_res.returncode != 0
        assert "SHA256 mismatch" in bad_res.stderr
        assert not (install_dir / "maiyulao-cad").exists()

        def write_test_release(version: str) -> tuple[str, bytes]:
            asset = f"maiyulao-cad-{version}-{os_tag}-{arch_tag}.tar.gz"
            tar_buf = io.BytesIO()
            with tarfile.open(fileobj=tar_buf, mode="w:gz") as tf:
                script_bytes = f"#!/bin/sh\necho 'maiyulao-cad {version[1:]}-test'\n".encode()
                ti = tarfile.TarInfo(name="maiyulao-cad")
                ti.size = len(script_bytes)
                ti.mode = 0o755
                tf.addfile(ti, io.BytesIO(script_bytes))
            archive_bytes = tar_buf.getvalue()
            (serve_dir / asset).write_bytes(archive_bytes)
            return asset, archive_bytes

        # 2. Unpinned version falls back to HTTPS SHA256SUMS.txt: wrong checksum rejected.
        custom_ver = "v99.0.0"
        custom_asset, _ = write_test_release(custom_ver)
        (serve_dir / "SHA256SUMS.txt").write_text(
            f"{'0' * 64}  {custom_asset}\n",
            encoding="utf-8",
        )
        custom_env = {
            **bad_env,
            "MAIYULAO_CAD_VERSION": custom_ver,
        }
        mismatch_res = subprocess.run(
            ["sh", str(REPO_ROOT / "install.sh")],
            capture_output=True,
            text=True,
            env=custom_env,
            check=False,
        )
        assert mismatch_res.returncode != 0
        assert "SHA256 mismatch" in mismatch_res.stderr
        assert not (install_dir / "maiyulao-cad").exists()

        # Install to an absolute path, then replace that installation via a relative path.
        for version, destination in ((custom_ver, str(install_dir)), ("v99.0.1", install_dir.name)):
            asset, archive_bytes = write_test_release(version)
            (serve_dir / "SHA256SUMS.txt").write_text(
                f"{hashlib.sha256(archive_bytes).hexdigest()}  {asset}\n",
                encoding="utf-8",
            )
            ok_res = subprocess.run(
                ["sh", str(REPO_ROOT / "install.sh")],
                cwd=tmp_path,
                capture_output=True,
                text=True,
                env={
                    **custom_env,
                    "MAIYULAO_CAD_VERSION": version,
                    "MAIYULAO_CAD_INSTALL_DIR": destination,
                },
                check=False,
            )
            assert ok_res.returncode == 0, ok_res.stderr
            expected_version = f"maiyulao-cad {version[1:]}-test"
            assert expected_version in ok_res.stdout
            alias = install_dir / "cadpeek-rs"
            assert alias.is_file(), f"broken installed alias: {alias.readlink()}"
            for executable in (install_dir / "maiyulao-cad", alias):
                assert subprocess.check_output([executable, "--version"], text=True).strip() == expected_version
    finally:
        httpd.shutdown()
        httpd.server_close()


def test_readme_and_dockerfile_claims_are_verifiable() -> None:
    """Issue #37: README.md, README_ZH.md, and Dockerfile must make verifiable performance, offline, and size claims."""
    readme_en = (REPO_ROOT / "README.md").read_text(encoding="utf-8")
    readme_zh = (REPO_ROOT / "README_ZH.md").read_text(encoding="utf-8")
    dockerfile = (REPO_ROOT / "Dockerfile").read_text(encoding="utf-8")

    # Stale unverifiable claims removed
    for text, name in ((readme_en, "README.md"), (readme_zh, "README_ZH.md"), (dockerfile, "Dockerfile")):
        assert "~80 MB" not in text, f"{name} still claims ~80 MB Docker image"
    assert "median 31 ms/file" not in readme_en
    assert "中位 31 毫秒/张" not in readme_zh

    # Verifiable public entrypoints & community attribution in commercial READMEs
    for text in (readme_en, readme_zh):
        assert "maiyulao-cad --help" in text
        assert "pip install maiyulao-cad" in text
        assert "https://linux.do" in text
    assert "fonts-noto-cjk" in dockerfile

    # Reproducible benchmark scripts remain present on disk
    for bench_script in (
        "scripts/eval/action_sweep.py",
        "scripts/eval/scale_baseline.py",
        "scripts/eval/curve_regression.py",
        "scripts/run_public_dwg_suite.py",
    ):
        assert (REPO_ROOT / bench_script).is_file(), f"Documented benchmark script missing: {bench_script}"
