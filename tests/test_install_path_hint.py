"""Offline POSIX installer test for choosing the newly installed command."""

import hashlib
import os
import platform
import shutil
import subprocess
import tarfile
from pathlib import Path

import pytest


@pytest.mark.skipif(platform.system() not in ("Linux", "Darwin"), reason="POSIX installer")
@pytest.mark.parametrize("shell", ["sh", "bash"])
def test_install_reports_when_a_previous_binary_still_wins_on_path(tmp_path: Path, shell: str) -> None:
    if shutil.which(shell) is None:
        pytest.skip(f"Missing test shell: {shell}")
    system = platform.system().lower()
    machine = platform.machine().lower()
    if machine in ("x86_64", "amd64"):
        arch = "x86_64"
    elif machine in ("arm64", "aarch64"):
        arch = "arm64" if system == "darwin" else "aarch64"
    else:
        pytest.skip(f"Unsupported test host: {machine}")

    version = "v99.8.7"
    asset = f"maiyulao-cad-{version}-{system}-{arch}.tar.gz"
    fixture = tmp_path / "fixture"
    fixture.mkdir()
    new_binary = fixture / "maiyulao-cad"
    new_binary.write_text("#!/bin/sh\necho 'maiyulao-cad 99.8.7-test'\n", encoding="utf-8")
    new_binary.chmod(0o755)
    archive = fixture / asset
    with tarfile.open(archive, "w:gz") as tar:
        tar.add(new_binary, arcname="maiyulao-cad")
    (fixture / "SHA256SUMS.txt").write_text(
        f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {asset}\n",
        encoding="utf-8",
    )

    old_dir = tmp_path / "old bin"
    old_dir.mkdir()
    old_binary = old_dir / "maiyulao-cad"
    old_binary.write_text("#!/bin/sh\necho 'maiyulao-cad 99.8.6-test'\n", encoding="utf-8")
    old_binary.chmod(0o755)

    mocks = tmp_path / "mocks"
    mocks.mkdir()
    fake_curl = mocks / "curl"
    fake_curl.write_text(
        "#!/bin/sh\nset -eu\n"
        'while [ "$#" -gt 0 ]; do\n'
        '  case "$1" in\n'
        '    -o) out="$2"; shift ;;\n'
        '    https://offline.example/*) filename="${1##*/}" ;;\n'
        '  esac\n'
        '  shift\n'
        'done\n'
        'cp "${TEST_RELEASE_DIR}/${filename}" "$out"\n',
        encoding="utf-8",
    )
    fake_curl.chmod(0o755)
    install_dir = tmp_path / "new bin"
    script = Path(__file__).resolve().parents[1] / "install.sh"
    env = {
        **os.environ,
        "TEST_RELEASE_DIR": str(fixture),
        "MAIYULAO_CAD_VERSION": version,
        "MAIYULAO_CAD_DOWNLOAD_BASE": "https://offline.example",
        # A relative destination is still printed as a usable absolute PATH entry.
        "MAIYULAO_CAD_INSTALL_DIR": install_dir.name,
        "MAIYULAO_SKIP_VERIFY": "0",
        "TERMUX_VERSION": "",
    }

    def run(*dirs: Path) -> tuple[str, str, str]:
        command_env = {**env, "PATH": os.pathsep.join(map(str, (mocks, *dirs, os.environ["PATH"])))}
        result = subprocess.run(
            [shell], input=script.read_text(encoding="utf-8"), cwd=tmp_path,
            env=command_env, check=True, capture_output=True, text=True,
        )
        command = shutil.which("maiyulao-cad", path=command_env["PATH"])
        assert command is not None
        version_output = subprocess.check_output([command, "--version"], text=True).strip()
        assert "maiyulao-cad 99.8.7-test" in result.stdout
        return version_output, result.stdout, result.stderr

    active, stdout, stderr = run(old_dir, install_dir)
    assert active == "maiyulao-cad 99.8.6-test"
    assert f"PATH currently resolves maiyulao-cad to {old_binary}" in stderr
    assert f"Add to PATH: put {install_dir.resolve()} first." in stdout
    assert (install_dir / "cadpeek-rs").resolve(strict=True) == install_dir / "maiyulao-cad"
    assert subprocess.check_output(
        [install_dir / "cadpeek-rs", "--version"], text=True
    ).strip() == "maiyulao-cad 99.8.7-test"

    active, stdout, stderr = run(install_dir, old_dir)
    assert active == "maiyulao-cad 99.8.7-test"
    assert "PATH currently resolves" not in stderr
    assert "Add to PATH:" not in stdout

    linked_dir = tmp_path / "linked bin"
    linked_dir.mkdir()
    (linked_dir / "maiyulao-cad").symlink_to(install_dir / "maiyulao-cad")
    active, stdout, stderr = run(linked_dir, old_dir)
    assert active == "maiyulao-cad 99.8.7-test"
    assert "PATH currently resolves" not in stderr
    assert "Add to PATH:" not in stdout
