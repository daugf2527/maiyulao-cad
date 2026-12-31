"""The POSIX installer accepts a pinned version with or without the leading "v"."""

import os
import platform
import re
import subprocess
from pathlib import Path

import pytest


@pytest.mark.skipif(platform.system() not in ("Linux", "Darwin"), reason="POSIX installer")
@pytest.mark.parametrize(
    ("pinned", "tag"),
    [("12.0.0", "v12.0.0"), ("v12.0.0", "v12.0.0"), ("nightly", "nightly")],
)
def test_pinned_version_maps_to_release_tag(pinned: str, tag: str) -> None:
    script = (Path(__file__).resolve().parents[1] / "install.sh").read_text(encoding="utf-8")
    function = re.search(r"^resolve_version\(\) \{\n.*?^\}\n", script, re.M | re.S)
    assert function is not None
    result = subprocess.run(
        ["sh", "-c", function.group(0) + "resolve_version"],
        env={**os.environ, "MAIYULAO_CAD_VERSION": pinned},
        check=True, capture_output=True, text=True,
    )
    assert result.stdout == tag
