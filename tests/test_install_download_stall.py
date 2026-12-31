"""Offline POSIX installer test: a stalled download must fall through to the next source."""

import hashlib
import io
import os
import platform
import subprocess
import tarfile
from pathlib import Path

import pytest

# Serves release files from TEST_RELEASE_DIR. For the stalled host it behaves like real curl:
# with a low-speed limit it gives up with exit code 28; without one it would hang forever,
# reported here as exit code 97 plus a marker file so the test fails fast instead of blocking.
FAKE_CURL = """#!/bin/sh
set -eu
limit=0; seconds=0; url=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift ;;
    --speed-limit) limit="$2"; shift ;;
    --speed-time) seconds="$2"; shift ;;
    https://*) url="$1" ;;
  esac
  shift
done
case "$url" in
  https://stalled.example/*)
    if [ "$limit" -gt 0 ] && [ "$seconds" -gt 0 ]; then exit 28; fi
    : > "${TEST_RELEASE_DIR}/hung"
    exit 97 ;;
esac
cp "${TEST_RELEASE_DIR}/${url##*/}" "$out"
"""


@pytest.mark.skipif(platform.system() not in ("Linux", "Darwin"), reason="POSIX installer")
@pytest.mark.parametrize("custom_base", [False, True])
def test_stalled_download_is_abandoned(tmp_path: Path, custom_base: bool) -> None:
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
    release = tmp_path / "release"
    release.mkdir()
    payload = b"#!/bin/sh\necho 'maiyulao-cad 99.8.7-test'\n"
    member = tarfile.TarInfo("maiyulao-cad")
    member.size = len(payload)
    member.mode = 0o755
    with tarfile.open(release / asset, "w:gz") as tar:
        tar.addfile(member, io.BytesIO(payload))
    digest = hashlib.sha256((release / asset).read_bytes()).hexdigest()
    (release / "SHA256SUMS.txt").write_text(f"{digest}  {asset}\n", encoding="utf-8")

    mocks = tmp_path / "mocks"
    mocks.mkdir()
    (mocks / "curl").write_text(FAKE_CURL, encoding="utf-8")
    (mocks / "curl").chmod(0o755)

    env = {
        **os.environ,
        "PATH": os.pathsep.join((str(mocks), os.environ["PATH"])),
        "TEST_RELEASE_DIR": str(release),
        "MAIYULAO_CAD_VERSION": version,
        "MAIYULAO_CAD_INSTALL_DIR": str(tmp_path / "bin"),
        "MAIYULAO_CAD_DOWNLOAD_BASE": "https://stalled.example" if custom_base else "",
        "GH_PROXY": "" if custom_base else "https://stalled.example",
        "MAIYULAO_SKIP_VERIFY": "0",
        "TERMUX_VERSION": "",
    }
    script = Path(__file__).resolve().parents[1] / "install.sh"
    result = subprocess.run(["sh", str(script)], env=env, capture_output=True, text=True, timeout=60)

    assert not (release / "hung").exists(), "download has no low-speed limit and would hang"
    if custom_base:
        # A custom base has no fallback source, so the installer must stop with curl's error.
        assert result.returncode == 28, result.stderr
    else:
        assert result.returncode == 0, result.stderr
        assert "SHA256 verified" in result.stdout
        assert "maiyulao-cad 99.8.7-test" in result.stdout
