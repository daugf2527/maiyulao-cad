"""Issue #1211: release governance gates — SemVer successor rules for `--bump` and per-channel sync status."""
from __future__ import annotations

import importlib.util
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
CI_DIR = REPO_ROOT / "scripts" / "ci"


def _load(path: Path):
    sys.path.insert(0, str(CI_DIR))
    try:
        spec = importlib.util.spec_from_file_location(f"_gov_{path.stem}", path)
        assert spec is not None and spec.loader is not None
        mod = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = mod
        spec.loader.exec_module(mod)
        return mod
    finally:
        sys.path.remove(str(CI_DIR))


sv = _load(CI_DIR / "sync_versions.py")
cvw = _load(REPO_ROOT / "scripts" / "channel_version_watch.py")


# --- SemVer precedence (SemVer 2.0.0 section 11 example chain) -------------------------------------------

SPEC_CHAIN = [
    "1.0.0-alpha",
    "1.0.0-alpha.1",
    "1.0.0-alpha.beta",
    "1.0.0-beta",
    "1.0.0-beta.2",
    "1.0.0-beta.11",
    "1.0.0-rc.1",
    "1.0.0",
    "1.0.1",
    "1.1.0",
    "2.0.0",
]


@pytest.mark.parametrize("i", range(len(SPEC_CHAIN) - 1))
def test_compare_semver_follows_spec_chain(i: int) -> None:
    lo, hi = SPEC_CHAIN[i], SPEC_CHAIN[i + 1]
    assert sv.compare_semver(lo, hi) == -1
    assert sv.compare_semver(hi, lo) == 1


def test_compare_semver_numeric_not_lexical_and_ignores_build_metadata() -> None:
    assert sv.compare_semver("13.10.0", "13.9.0") == 1
    assert sv.compare_semver("13.5.0+build.7", "13.5.0") == 0


@pytest.mark.parametrize("bad", ["01.2.3", "1.2", "1.2.3-01", "v1.2.3", "1.2.3-", "", "1.2.3.4"])
def test_parse_semver_rejects_invalid(bad: str) -> None:
    with pytest.raises(ValueError):
        sv.parse_semver(bad)


# --- version judgement: next_semver / successor_error ----------------------------------------------------


@pytest.mark.parametrize(
    ("current", "kind", "expected"),
    [
        ("13.5.0", "major", "14.0.0"),
        ("13.5.0", "minor", "13.6.0"),
        ("13.5.0", "patch", "13.5.1"),
        ("14.0.0-rc.1", "major", "14.0.0"),
        ("13.6.0-rc.1", "minor", "13.6.0"),
        ("13.5.1-rc.1", "patch", "13.5.1"),
        ("13.5.1-rc.1", "minor", "13.6.0"),
        ("13.5.1-rc.1", "major", "14.0.0"),
    ],
)
def test_next_semver(current: str, kind: str, expected: str) -> None:
    assert sv.next_semver(current, kind) == expected
    assert sv.successor_error(current, expected) is None


@pytest.mark.parametrize("new", ["13.5.1", "13.6.0", "14.0.0", "13.7.0", "15.0.0", "14.0.0-rc.1", "13.5.1+ci.3"])
def test_successor_accepts_legal_bumps(new: str) -> None:
    assert sv.successor_error("13.5.0", new) is None


@pytest.mark.parametrize(
    ("new", "needle"),
    [
        ("13.5.0", "precedence"),
        ("13.5.0+build.1", "precedence"),
        ("13.4.9", "precedence"),
        ("13.5.0-rc.1", "precedence"),
        ("12.99.99", "precedence"),
        ("14.1.0", "reset minor and patch"),
        ("14.0.3", "reset minor and patch"),
        ("13.6.1", "reset patch"),
        ("13.6", "Invalid SemVer"),
    ],
)
def test_successor_rejects_illegal_bumps(new: str, needle: str) -> None:
    err = sv.successor_error("13.5.0", new)
    assert err is not None and needle in err


def test_prerelease_graduates_to_its_release() -> None:
    assert sv.successor_error("14.0.0-rc.1", "14.0.0") is None
    assert sv.successor_error("14.0.0-rc.1", "14.0.0-rc.2") is None
    assert sv.successor_error("14.0.0-rc.2", "14.0.0-rc.1") is not None


# --- `--bump` CLI on a sandboxed copy of every managed manifest ------------------------------------------


@pytest.fixture()
def sandbox(tmp_path: Path) -> Path:
    root = tmp_path / "repo"
    for rel in ("scripts/ci/sync_versions.py", *sv.ALL_MANAGED_FILES):
        dst = root / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(REPO_ROOT / rel, dst)
    return root


def _bump(root: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(root / "scripts/ci/sync_versions.py"), "--bump", *args],
        cwd=root,
        capture_output=True,
        text=True,
        check=False,
    )


def _cargo_version(root: Path) -> str:
    return sv._read_toml_package_version(root / "rust/cadpeek_rs/Cargo.toml")


def test_bump_keyword_computes_next_minor_for_every_tier_a_manifest(sandbox: Path) -> None:
    current = _cargo_version(sandbox)
    expected = sv.next_semver(current, "minor")
    res = _bump(sandbox, "minor")
    assert res.returncode == 0, res.stderr
    assert _cargo_version(sandbox) == expected
    assert json.loads((sandbox / "package.json").read_text(encoding="utf-8"))["version"] == expected
    mkt = json.loads((sandbox / ".claude-plugin/marketplace.json").read_text(encoding="utf-8"))
    assert mkt["plugins"][0]["version"] == expected


@pytest.mark.parametrize("kind", ["downgrade", "same", "no-reset"])
def test_bump_refuses_non_successor_and_leaves_files_untouched(sandbox: Path, kind: str) -> None:
    current = _cargo_version(sandbox)
    (major, minor, patch), _ = sv.parse_semver(current)
    target = {
        "downgrade": f"{major - 1}.0.0",
        "same": current,
        "no-reset": f"{major + 1}.{minor + 1}.0",
    }[kind]
    before = {rel: (sandbox / rel).read_bytes() for rel in sv.ALL_MANAGED_FILES}
    res = _bump(sandbox, target)
    assert res.returncode == 2
    assert "Refusing bump" in res.stderr
    assert {rel: (sandbox / rel).read_bytes() for rel in sv.ALL_MANAGED_FILES} == before


def test_bump_force_repairs_a_mistaken_bump(sandbox: Path) -> None:
    current = _cargo_version(sandbox)
    assert _bump(sandbox, "major").returncode == 0
    res = _bump(sandbox, current, "--force")
    assert res.returncode == 0, res.stderr
    assert _cargo_version(sandbox) == current


# --- per-channel sync status (scripts/channel_version_watch.py) -------------------------------------------


def _probe(value):
    def probe():
        if isinstance(value, Exception):
            raise value
        return value

    return probe


def _channels(**versions):
    return [(name, _probe(v), f"fix {name}") for name, v in versions.items()]


@pytest.mark.parametrize(
    ("version", "latest", "status"),
    [
        ("13.5.0", "13.5.0", "ok"),
        ("v13.5.0", "13.5.0", "ok"),
        ("13.6.0", "13.5.0", "ok"),
        ("13.10.0", "13.9.0", "ok"),
        ("13.4.0", "13.5.0", "stale"),
        ("13.6.0-rc.1", "13.6.0", "stale"),  # old tuple compare reported this prerelease as ok
        ("13.5.0", "13.5.1", "stale"),
        (None, "13.5.0", "missing"),
        ("?", "13.5.0", "unknown"),
        ("latest", "13.5.0", "unknown"),
    ],
)
def test_classify_uses_semver_precedence(version, latest: str, status: str) -> None:
    assert cvw.classify(version, latest) == status


def test_winget_picks_highest_semver_directory() -> None:
    assert cvw.max_semver(["13.9.0", "13.10.0", "13.10.0-rc.1", ".validation"]) == "13.10.0"
    assert cvw.max_semver([".validation"]) is None


def test_evaluate_and_exit_codes() -> None:
    aligned = cvw.evaluate("13.5.0", _channels(npm="13.5.0", PyPI="13.5.0"))
    assert {r["status"] for r in aligned} == {"ok"}
    assert cvw.exit_code(aligned) == 0

    errors_only = cvw.evaluate("13.5.0", _channels(npm="13.5.0", winget=OSError("rate limit")))
    assert [r["status"] for r in errors_only] == ["ok", "error"]
    assert cvw.exit_code(errors_only) == 2, "probe failure must not be reported as aligned or stale"

    lagging = cvw.evaluate("13.5.0", _channels(npm="13.4.0", winget=OSError("x"), crates=None))
    assert [r["status"] for r in lagging] == ["stale", "error", "missing"]
    assert cvw.exit_code(lagging) == 1


def test_main_tag_overrides_github_and_emits_json(capsys: pytest.CaptureFixture[str]) -> None:
    def github_must_not_be_called():
        raise AssertionError("--tag must not probe GitHub")

    rc = cvw.main(["--json", "--tag", "v13.6.0"], channels=_channels(npm="13.5.0"), github_latest=github_must_not_be_called)
    assert rc == 1
    report = json.loads(capsys.readouterr().out)
    assert report["latest"] == "13.6.0"
    assert report["channels"][0]["status"] == "stale"


def test_main_reports_unreachable_github_instead_of_crashing(capsys: pytest.CaptureFixture[str]) -> None:
    def github_down():
        raise OSError("HTTP Error 403: rate limit exceeded")

    assert cvw.main([], channels=_channels(npm="13.5.0"), github_latest=github_down) == 2
    assert "GitHub latest release probe failed" in capsys.readouterr().err


@pytest.mark.parametrize("tag", ["not-a-version", "13.6", "vv13.5.0"])
def test_main_rejects_invalid_tag(tag: str) -> None:
    assert cvw.main(["--tag", tag], channels=_channels(npm="13.5.0")) == 2


def test_main_tag_equals_whitespace_and_missing_value() -> None:
    def github_must_not_be_called():
        raise AssertionError("--tag must not probe GitHub")

    assert cvw.main(["--tag= v13.5.0"], channels=_channels(npm="13.5.0"), github_latest=github_must_not_be_called) == 0
    assert cvw.main(["--tag"], channels=_channels(npm="13.5.0"), github_latest=github_must_not_be_called) == 2


# --- LobeHub Marketplace binding (lhm.plugin.json, PR #1449) ---------------------------------------------

LHM = "lhm.plugin.json"
# Fields `lhm plugin publish/update` accept; anything else is silently stripped by the server.
LHM_SCHEMA_FIELDS = {
    "identifier", "name", "version", "artifacts", "author", "authorUrl", "category", "cloudEndpoint",
    "deploymentOptions", "description", "homepage", "icon", "localizations", "prompts", "resources", "tags", "tools",
}


def _lhm(root: Path = REPO_ROOT) -> dict:
    return json.loads((root / LHM).read_text(encoding="utf-8"))


def test_lhm_manifest_is_a_valid_owner_declaration() -> None:
    m = _lhm()
    for key in ("identifier", "name", "version"):
        assert isinstance(m.get(key), str) and m[key].strip(), key
    assert re.fullmatch(r"[\da-z][\d_a-z-]*", m["identifier"])
    stripped = set(m) - LHM_SCHEMA_FIELDS
    assert not stripped, f"fields LobeHub silently drops (dead config): {sorted(stripped)}"
    assert m["homepage"].startswith("https://github.com/") and m["homepage"].endswith("/maiyulao-cad")


def test_lhm_identifier_is_the_live_listing_the_readme_badge_and_watchdog_point_at() -> None:
    # Update requires the exact existing identifier: re-deriving it from the new org
    # (maiyulao-collective-...) would fork a second listing instead of refreshing 9.0.0.
    ident = _lhm()["identifier"]
    badge = set(re.findall(r"lobehub\.com/(?:badge/)?mcp/([\w-]+)", (REPO_ROOT / "README.md").read_text(encoding="utf-8")))
    assert badge == {ident}
    assert cvw.lobehub_identifier() == ident
    assert cvw.LOBEHUB_PLUGIN_API.format(ident) == f"https://market.lobehub.com/api/v1/plugins/{ident}"


def test_lhm_manifest_is_tier_a_and_tracks_the_canonical_version() -> None:
    assert LHM in sv.JSON_TOP_VERSION_MANIFESTS
    assert _lhm()["version"] == _cargo_version(REPO_ROOT)


def test_bump_rewrites_lhm_version_but_keeps_the_listing_identifier(sandbox: Path) -> None:
    before = _lhm(sandbox)
    expected = sv.next_semver(_cargo_version(sandbox), "patch")
    res = _bump(sandbox, "patch")
    assert res.returncode == 0, res.stderr
    after = _lhm(sandbox)
    assert after["version"] == expected
    assert {k: v for k, v in after.items() if k != "version"} == {k: v for k, v in before.items() if k != "version"}


def test_check_rejects_a_lagging_lhm_manifest(sandbox: Path) -> None:
    m = _lhm(sandbox)
    m["version"] = "9.0.0"
    (sandbox / LHM).write_text(json.dumps(m, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    res = subprocess.run(
        [sys.executable, str(sandbox / "scripts/ci/sync_versions.py"), "--check"],
        cwd=sandbox, capture_output=True, text=True, check=False,
    )
    assert res.returncode == 1
    assert "Tier-A mismatch: lhm.plugin.json has '9.0.0'" in res.stderr


def _lobehub_api(payload_or_exc, seen: list[str]):
    def get_json(url: str):
        seen.append(url)
        if isinstance(payload_or_exc, Exception):
            raise payload_or_exc
        return payload_or_exc

    return get_json


def test_lobehub_probe_reads_the_bound_listing_and_flags_the_9_0_0_lag() -> None:
    ident = cvw.lobehub_identifier()
    seen: list[str] = []
    v = cvw.probe_lobehub(get_json=_lobehub_api({"identifier": ident, "version": "9.0.0", "isClaimed": False}, seen))
    assert seen == [f"https://market.lobehub.com/api/v1/plugins/{ident}"]
    assert v == "9.0.0"
    assert cvw.classify(v, _lhm()["version"]) == "stale"
    assert cvw.classify(cvw.probe_lobehub(get_json=_lobehub_api({"identifier": ident, "version": _lhm()["version"]}, [])), _lhm()["version"]) == "ok"


def test_lobehub_probe_missing_listing_and_binding_mismatch() -> None:
    import urllib.error

    gone = urllib.error.HTTPError("u", 404, "Not Found", None, None)
    assert cvw.probe_lobehub("daugf2527-maiyulao-cad", _lobehub_api(gone, [])) is None
    with pytest.raises(ValueError, match="maiyulao-collective-maiyulao-cad"):
        cvw.probe_lobehub("daugf2527-maiyulao-cad", _lobehub_api({"identifier": "maiyulao-collective-maiyulao-cad", "version": "14.0.0"}, []))
    boom = urllib.error.HTTPError("u", 503, "Unavailable", None, None)
    with pytest.raises(urllib.error.HTTPError):
        cvw.probe_lobehub("daugf2527-maiyulao-cad", _lobehub_api(boom, []))


def test_watchdog_lobehub_channel_uses_the_structured_probe_not_a_page_scrape() -> None:
    (entry,) = [c for c in cvw.CHANNELS if c[0] == "LobeHub"]
    assert entry[1] is cvw.probe_lobehub
    assert "lhm plugin claim" in entry[2] and "lhm plugin update" in entry[2]
