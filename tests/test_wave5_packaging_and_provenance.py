"""Wave 5 regression gates for packaging, release/CI hardening, docs verifiability, and fixture provenance (#30, #36, #37, #38, #40)."""
from __future__ import annotations

import copy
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


_PROVENANCE_ROW_RE = re.compile(r"^\|\s*`")


def _parse_markdown_provenance_table(md_path: Path) -> dict[str, dict[str, str]]:
    """Parse a fixture provenance manifest into ``{path: row}``.

    A path may be registered exactly once, even when both rows are identical:
    two branches that each register the same fixture merge as two non-adjacent
    hunks without a textual conflict, so the duplicate must fail here, naming
    both lines, rather than letting one row silently shadow the other.
    """
    rows: dict[str, dict[str, str]] = {}
    first_line: dict[str, int] = {}
    for lineno, raw_line in enumerate(md_path.read_text(encoding="utf-8").splitlines(), start=1):
        line = raw_line.strip()
        # A data row's first cell is a backticked path; cell padding is
        # insignificant in Markdown tables, so ``|   `x``` is the same row.
        if not _PROVENANCE_ROW_RE.match(line):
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
        assert rel_path not in rows, (
            f"Duplicate provenance entry for {rel_path} in {md_path}: "
            f"lines {first_line.get(rel_path)} and {lineno}; keep exactly one row"
        )
        first_line[rel_path] = lineno
        rows[rel_path] = {
            "bytes": size_str,
            "format": fmt,
            "license": lic,
            "sha256": sha,
            "source": source,
        }
    return rows


def _fixture_provenance_errors(rel: str, data: bytes, entry: dict[str, str]) -> list[str]:
    """Check one tracked fixture's bytes against its PROVENANCE.md row (Issue #38).

    Returns human-readable violations; an empty list means the row pins exactly
    these bytes under an approved non-copyleft license with upstream evidence.
    """
    errors: list[str] = []
    if not HEX64_RE.match(entry["sha256"]):
        errors.append(f"Invalid SHA-256 for {rel}: {entry['sha256']!r}")
    actual_sha = hashlib.sha256(data).hexdigest()
    if actual_sha != entry["sha256"]:
        errors.append(
            f"SHA-256 mismatch for {rel}: PROVENANCE.md={entry['sha256']} vs disk={actual_sha}"
        )
    if not entry["bytes"].isdigit() or int(entry["bytes"]) != len(data):
        errors.append(
            f"Byte size mismatch for {rel}: PROVENANCE.md={entry['bytes']} vs disk={len(data)}"
        )
    if entry["license"] not in ALLOWED_FIXTURE_LICENSES:
        errors.append(f"Unapproved fixture license {entry['license']!r} on {rel}")
    upper_blob = (entry["license"] + " " + entry["source"]).upper()
    for bad in FORBIDDEN_LICENSE_TOKENS:
        if bad in upper_blob:
            errors.append(f"Forbidden copyleft/GPL token {bad!r} in provenance for {rel}")
    if len(entry["source"]) < 12:
        errors.append(f"Missing upstream/generator evidence for {rel}")
    return errors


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
        data = p.read_bytes()
        errors = _fixture_provenance_errors(rel, data, entry)
        assert not errors, "\n".join(errors)
        actual_sha = hashlib.sha256(data).hexdigest()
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


def _provenance_row(rel: str, data: bytes, **overrides: str) -> dict[str, str]:
    row = {
        "bytes": str(len(data)),
        "format": "YAML",
        "license": "MIT",
        "sha256": hashlib.sha256(data).hexdigest(),
        "source": "Repository-authored synthetic fixture for the provenance gate",
    }
    row.update(overrides)
    return row


def test_fixture_provenance_check_accepts_exactly_pinned_row() -> None:
    data = b"name: CI\n"
    assert _fixture_provenance_errors("tests/fixtures/x.yml", data, _provenance_row("x", data)) == []


@pytest.mark.parametrize(
    ("overrides", "needle"),
    [
        ({"sha256": "0" * 64}, "SHA-256 mismatch"),
        ({"sha256": "not-a-digest"}, "Invalid SHA-256"),
        ({"bytes": "8"}, "Byte size mismatch"),
        ({"bytes": ""}, "Byte size mismatch"),
        ({"license": "AGPL-3.0-only"}, "Unapproved fixture license"),
        ({"source": "copied from a GPL project"}, "Forbidden copyleft/GPL token"),
        ({"source": "?"}, "Missing upstream/generator evidence"),
    ],
)
def test_fixture_provenance_check_rejects_unpinned_or_copyleft_rows(
    overrides: dict[str, str], needle: str
) -> None:
    data = b"name: CI\n"
    errors = _fixture_provenance_errors("tests/fixtures/x.yml", data, _provenance_row("x", data, **overrides))
    assert any(needle in e for e in errors), errors


def test_fixture_provenance_check_rejects_one_byte_edit() -> None:
    data = b"name: CI\n"
    row = _provenance_row("x", data)
    assert _fixture_provenance_errors("tests/fixtures/x.yml", b"name: CJ\n", row)


_MANIFEST_HEAD = (
    "# Provenance\n\n"
    "| Path | Bytes | Format | License | SHA-256 | Source |\n"
    "|---|---|---|---|---|---|\n"
)


def _manifest_row(rel: str, sha: str = "a" * 64, source: str = "Repository-authored fixture") -> str:
    return f"| `{rel}` | 9 | YAML | `MIT` | `{sha}` | {source} |\n"


def test_provenance_parser_accepts_distinct_rows(tmp_path: Path) -> None:
    md = tmp_path / "PROVENANCE.md"
    md.write_text(
        _MANIFEST_HEAD + _manifest_row("tests/fixtures/a.yml") + _manifest_row("tests/fixtures/b.yml"),
        encoding="utf-8",
    )
    rows = _parse_markdown_provenance_table(md)
    assert set(rows) == {"tests/fixtures/a.yml", "tests/fixtures/b.yml"}
    assert rows["tests/fixtures/a.yml"]["sha256"] == "a" * 64


def test_provenance_parser_accepts_empty_table(tmp_path: Path) -> None:
    md = tmp_path / "PROVENANCE.md"
    md.write_text(_MANIFEST_HEAD, encoding="utf-8")
    assert _parse_markdown_provenance_table(md) == {}


@pytest.mark.parametrize(
    "second",
    [
        # Byte-identical copy: what a clean merge of two branches that both
        # registered the same fixture produces (PR #1097 vs #1095).
        _manifest_row("tests/fixtures/a.yml"),
        # Same path, different description and digest.
        _manifest_row("tests/fixtures/a.yml", sha="b" * 64, source="Another origin text"),
        # Same path with extra cell padding must still be recognised.
        "|   `tests/fixtures/a.yml`   | 9 | YAML | `MIT` | `" + "a" * 64 + "` | Repository-authored fixture |\n",
    ],
    ids=["identical", "divergent", "padded"],
)
def test_provenance_parser_rejects_duplicate_rows_with_both_line_numbers(tmp_path: Path, second: str) -> None:
    md = tmp_path / "PROVENANCE.md"
    md.write_text(
        _MANIFEST_HEAD
        + _manifest_row("tests/fixtures/a.yml")
        + _manifest_row("tests/fixtures/b.yml")
        + second,
        encoding="utf-8",
    )
    with pytest.raises(AssertionError, match=r"Duplicate provenance entry for tests/fixtures/a\.yml .*lines 5 and 7"):
        _parse_markdown_provenance_table(md)


def test_provenance_parser_does_not_conflate_paths_sharing_a_prefix(tmp_path: Path) -> None:
    md = tmp_path / "PROVENANCE.md"
    md.write_text(
        _MANIFEST_HEAD + _manifest_row("tests/fixtures/a.yml") + _manifest_row("tests/fixtures/a.yml.bak"),
        encoding="utf-8",
    )
    assert set(_parse_markdown_provenance_table(md)) == {"tests/fixtures/a.yml", "tests/fixtures/a.yml.bak"}


@pytest.mark.parametrize(
    "manifest", ["tests/fixtures/PROVENANCE.md", "tests/fixtures/public_dwgs/PROVENANCE.md"]
)
def test_every_provenance_manifest_registers_each_path_once(manifest: str) -> None:
    md = REPO_ROOT / manifest
    seen: dict[str, int] = {}
    dupes: list[str] = []
    for lineno, line in enumerate(md.read_text(encoding="utf-8").splitlines(), start=1):
        if not _PROVENANCE_ROW_RE.match(line.strip()):
            continue
        m = re.match(r"^\|\s*`([^`]+)`\s*\|", line.strip())
        if not m:
            continue
        if m.group(1) in seen:
            dupes.append(f"{m.group(1)} (lines {seen[m.group(1)]} and {lineno})")
        seen.setdefault(m.group(1), lineno)
    assert seen, f"{manifest} has no provenance rows"
    assert not dupes, f"{manifest} registers paths more than once: {dupes}"


def _git_blob_sha1(data: bytes) -> str:
    """Git blob id of ``data`` with CRLF folded to LF (immune to ``core.autocrlf``)."""
    lf = data.replace(b"\r\n", b"\n")
    return hashlib.sha1(b"blob %d\0" % len(lf) + lf).hexdigest()


def _workflow_snapshot_provenance_errors(data: bytes, source: str, blob_pin: str, commit: str) -> list[str]:
    """Check that a frozen workflow snapshot's provenance row, its bytes and the
    git blob pinned by its consuming test all describe one and the same file."""
    errors: list[str] = []
    actual = _git_blob_sha1(data)
    if actual != blob_pin:
        errors.append(f"git blob of the snapshot is {actual}, but the consuming test pins {blob_pin}")
    if f"`{blob_pin}`" not in source:
        errors.append(f"provenance source does not cite the pinned git blob `{blob_pin}`")
    if f"`{commit}`" not in source or ".github/workflows/ci.yml" not in source:
        errors.append(f"provenance source does not cite `{commit}` and .github/workflows/ci.yml")
    return errors


def test_frozen_pre_993_workflow_provenance_agrees_with_its_blob_pin() -> None:
    """The frozen workflow snapshot is pinned twice (sha256 here, git blob in
    test_ci_path_filters.py); both pins and the cited commit must describe one file.

    The path and blob are imported from the consuming test rather than scraped from
    its source text, so the two cannot drift and a cosmetic rewrite of that
    assignment (annotation, quoting, wrapping) cannot break this gate.
    """
    from test_ci_path_filters import PRE_993_WORKFLOW, PRE_993_WORKFLOW_BLOB

    rel = PRE_993_WORKFLOW.relative_to(REPO_ROOT).as_posix()
    rows = _parse_markdown_provenance_table(REPO_ROOT / "tests" / "fixtures" / "PROVENANCE.md")
    assert rel in rows, f"{rel} must be registered in tests/fixtures/PROVENANCE.md"
    data = PRE_993_WORKFLOW.read_bytes()
    assert _fixture_provenance_errors(rel, data, rows[rel]) == []
    assert _workflow_snapshot_provenance_errors(data, rows[rel]["source"], PRE_993_WORKFLOW_BLOB, "fe153e8") == []


_SNAPSHOT = b"name: CI\non: [push]\n"
_SNAPSHOT_BLOB = _git_blob_sha1(_SNAPSHOT)
_SNAPSHOT_SOURCE = f"Verbatim `.github/workflows/ci.yml` at commit `fe153e8` (git blob `{_SNAPSHOT_BLOB}`)"


def test_git_blob_sha1_matches_git_and_folds_crlf() -> None:
    # `printf 'name: CI\n' | git hash-object --stdin`
    assert _git_blob_sha1(b"name: CI\n") == "58439813fe88d3d045a3093999f382522a7a7327"
    assert _git_blob_sha1(b"name: CI\r\n") == _git_blob_sha1(b"name: CI\n")
    assert _git_blob_sha1(b"") == "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"


def test_workflow_snapshot_provenance_accepts_consistent_pins() -> None:
    assert _workflow_snapshot_provenance_errors(_SNAPSHOT, _SNAPSHOT_SOURCE, _SNAPSHOT_BLOB, "fe153e8") == []
    # A CRLF checkout of the same snapshot is the same git blob.
    crlf = _SNAPSHOT.replace(b"\n", b"\r\n")
    assert _workflow_snapshot_provenance_errors(crlf, _SNAPSHOT_SOURCE, _SNAPSHOT_BLOB, "fe153e8") == []


@pytest.mark.parametrize(
    ("data", "source", "pin", "needle"),
    [
        # Snapshot edited by one byte: bytes no longer match the pinned blob.
        (_SNAPSHOT.replace(b"push", b"pull"), _SNAPSHOT_SOURCE, _SNAPSHOT_BLOB, "consuming test pins"),
        # Consuming test re-pinned to another blob while PROVENANCE.md still cites the old one.
        (_SNAPSHOT, _SNAPSHOT_SOURCE, "0" * 40, "consuming test pins"),
        # PROVENANCE.md cites a different blob than the one pinned.
        (_SNAPSHOT, _SNAPSHOT_SOURCE.replace(_SNAPSHOT_BLOB, "f" * 40), _SNAPSHOT_BLOB, "does not cite the pinned git blob"),
        # Pin only appears as a prefix of a longer token, not as the cited blob.
        (_SNAPSHOT, f"commit `fe153e8` .github/workflows/ci.yml blob `{_SNAPSHOT_BLOB}0`", _SNAPSHOT_BLOB,
         "does not cite the pinned git blob"),
        # Wrong commit / wrong workflow file cited.
        (_SNAPSHOT, _SNAPSHOT_SOURCE.replace("`fe153e8`", "`abc1234`"), _SNAPSHOT_BLOB, "does not cite `fe153e8`"),
        (_SNAPSHOT, _SNAPSHOT_SOURCE.replace("ci.yml", "release.yml"), _SNAPSHOT_BLOB, "does not cite `fe153e8`"),
    ],
    ids=["edited-bytes", "repinned-test", "stale-provenance-blob", "blob-prefix-only", "wrong-commit", "wrong-file"],
)
def test_workflow_snapshot_provenance_rejects_drift(data: bytes, source: str, pin: str, needle: str) -> None:
    errors = _workflow_snapshot_provenance_errors(data, source, pin, "fe153e8")
    assert any(needle in e for e in errors), errors


# Exact per-job GITHUB_TOKEN scopes allowed above the read-only baseline (Issue #36).
# ``actions: read`` is granted only to the release CI gate and jobs consuming artifacts of another
# release.yml run (REST ``GET /actions/runs/{id}[/artifacts]`` and
# ``actions/download-artifact`` with ``run-id`` + ``github-token``), which GitHub
# documents as requiring a token with ``actions:read``.
ALLOWED_ELEVATED_JOB_PERMISSIONS: dict[str, dict[str, dict[str, str]]] = {
    "release.yml": {
        "publish-github-release": {"contents": "write"},
        "publish-recovered-arm": {"contents": "write", "id-token": "write"},
        "publish-pypi": {"contents": "read", "id-token": "write"},
        "publish-recovered-python": {"contents": "read", "id-token": "write"},
        "release-ci": {"contents": "read", "actions": "read"},
        "resolve-reuse": {"contents": "read", "actions": "read"},
        "reuse-verified-artifacts": {"contents": "read", "actions": "read"},
        "reuse-macos-arm64": {"contents": "read", "actions": "read"},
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
    "nightly.yml": {
        # Only on schedule/workflow_dispatch (never pull_request): peter-evans/create-pull-request
        # opens a manual-merge ratchet proposal branch and PR from the nightly report artifact.
        "ratchet-propose": {"contents": "write", "pull-requests": "write"},
    },
}

READ_ONLY_PERMISSIONS = {"contents": "read"}


def _workflow_permission_violations(
    wf_name: str, data: dict, job_allow: dict[str, dict[str, str]]
) -> list[str]:
    """Return every least-privilege violation in one parsed workflow (empty list == compliant).

    Allowlisted jobs must match their scopes *exactly* (no extra or broader scope);
    every other job may only narrow to ``{contents: read}`` or inherit the top level.
    Allowlist entries for jobs that no longer exist are reported as stale.
    """
    violations: list[str] = []
    top = data.get("permissions")
    if top != READ_ONLY_PERMISSIONS:
        violations.append(f"{wf_name} top-level permissions must be strictly {READ_ONLY_PERMISSIONS}, got {top}")
    jobs = data.get("jobs") or {}
    for job_id, job_cfg in jobs.items():
        perms = (job_cfg or {}).get("permissions")
        if perms is None:
            continue
        expected = job_allow.get(job_id, READ_ONLY_PERMISSIONS)
        if perms != expected:
            kind = "unexpected permissions" if job_id in job_allow else "should not request elevated permissions:"
            violations.append(f"{wf_name}:{job_id} {kind} {perms}, expected {expected}")
    for job_id in sorted(set(job_allow) - set(jobs)):
        violations.append(f"{wf_name}:{job_id} is allowlisted but no longer exists (stale elevated grant)")
    return violations


def test_workflow_least_privilege_permissions_and_checksum_publication() -> None:
    """Issue #36: workflow-level permissions must be read-only; release & CI downloads must verify SHA-256."""
    wf_dir = REPO_ROOT / ".github" / "workflows"
    violations: list[str] = []
    for wf_name, job_allow in ALLOWED_ELEVATED_JOB_PERMISSIONS.items():
        data = yaml.safe_load((wf_dir / wf_name).read_text(encoding="utf-8"))
        violations.extend(_workflow_permission_violations(wf_name, data, job_allow))
    assert not violations, "\n".join(violations)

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


def _release_workflow() -> dict:
    return yaml.safe_load((REPO_ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8"))


def test_actions_read_is_granted_only_to_ci_gate_and_cross_run_artifact_consumers() -> None:
    """Every job holding ``actions: read`` must actually inspect CI runs or read cross-run artifacts."""
    jobs = _release_workflow()["jobs"]
    holders = {j for j, cfg in jobs.items() if (cfg.get("permissions") or {}).get("actions")}
    assert holders == {"release-ci", "resolve-reuse", "reuse-verified-artifacts", "reuse-macos-arm64"}
    for job_id in holders:
        perms = jobs[job_id]["permissions"]
        assert perms["actions"] == "read", f"{job_id} must never get actions: {perms['actions']}"
        assert all(v == "read" for v in perms.values()), f"{job_id} must be read-only: {perms}"
        steps = jobs[job_id].get("steps") or []
        cross_run_download = any(
            str(st.get("uses", "")).startswith("actions/download-artifact@")
            and "run-id" in (st.get("with") or {})
            and "github-token" in (st.get("with") or {})
            for st in steps
        )
        runs_api = any("/actions/runs/" in str(st.get("run", "")) for st in steps)
        if job_id == "release-ci":
            assert any("release_ci_gate.py verify-release" in str(st.get("run", "")) for st in steps)
            continue
        assert cross_run_download or runs_api, f"{job_id} holds actions: read without any cross-run artifact access"


@pytest.mark.parametrize(
    ("job_id", "perms", "needle"),
    [
        # broader scope than allowlisted on a reuse job
        ("resolve-reuse", {"contents": "read", "actions": "write"}, "unexpected permissions"),
        # write escalation piggy-backing on the reuse job
        ("reuse-verified-artifacts", {"contents": "write", "actions": "read"}, "unexpected permissions"),
        # an allowlisted job silently dropping/changing its scope set is also a drift
        ("resolve-reuse", {"contents": "read"}, "unexpected permissions"),
        # a non-allowlisted job quietly acquiring actions: read
        ("build-linux", {"contents": "read", "actions": "read"}, "should not request elevated permissions"),
        # empty mapping is not the declared read-only baseline either
        ("build-sdist", {}, "should not request elevated permissions"),
    ],
)
def test_permission_gate_rejects_scope_drift(job_id: str, perms: dict, needle: str) -> None:
    data = _release_workflow()
    data["jobs"][job_id]["permissions"] = perms
    violations = _workflow_permission_violations("release.yml", data, ALLOWED_ELEVATED_JOB_PERMISSIONS["release.yml"])
    assert any(job_id in v and needle in v for v in violations), violations


def test_permission_gate_accepts_current_workflow_and_flags_stale_or_top_level_drift() -> None:
    data = _release_workflow()
    allow = ALLOWED_ELEVATED_JOB_PERMISSIONS["release.yml"]
    assert _workflow_permission_violations("release.yml", data, allow) == []

    removed = dict(data, jobs={k: v for k, v in data["jobs"].items() if k != "resolve-reuse"})
    assert any("stale elevated grant" in v for v in _workflow_permission_violations("release.yml", removed, allow))

    elevated_top = dict(data, permissions={"contents": "read", "actions": "read"})
    assert any("top-level" in v for v in _workflow_permission_violations("release.yml", elevated_top, allow))


# Third-party actions executing inside a job that holds write scopes must be pinned to a reviewed
# full commit SHA: a movable tag can be repointed to new code that inherits the write token.
# First-party ``actions/*`` (GitHub-owned, same trust domain as the runner) and local ``./``
# actions stay out of scope. The trailing ``# vX.Y.Z`` comment names the reviewed release so
# Dependabot keeps proposing bumps against the pin.
SHA_PINNED_WRITE_JOBS: dict[str, tuple[str, ...]] = {
    "nightly.yml": ("ratchet-propose",),
}
_FULL_SHA_USES = re.compile(r"^[^@\s]+@[0-9a-f]{40}$")
# Node 24 actions (peter-evans/create-pull-request v8+) require Actions Runner >= 2.327.1 on
# self-hosted runners; GitHub-hosted images always ship a current runner, so these write jobs
# must stay on GitHub-hosted labels unless a self-hosted runner version is verified first.
_GITHUB_HOSTED_LABEL = re.compile(r"^(ubuntu|windows|macos)-(latest|\d[\w.-]*)$")


def _write_job_supply_chain_violations(
    wf_name: str, data: dict, raw_text: str, job_ids: tuple[str, ...]
) -> list[str]:
    """Return every unpinned third-party action / non-GitHub-hosted runner in the listed write jobs."""
    violations: list[str] = []
    jobs = data.get("jobs") or {}
    for job_id in job_ids:
        cfg = jobs.get(job_id)
        if cfg is None:
            violations.append(f"{wf_name}:{job_id} is listed as a SHA-pinned write job but no longer exists")
            continue
        runs_on = cfg.get("runs-on")
        labels = runs_on if isinstance(runs_on, list) else [runs_on]
        if not labels or not all(isinstance(lb, str) and _GITHUB_HOSTED_LABEL.match(lb) for lb in labels):
            violations.append(
                f"{wf_name}:{job_id} runs-on {runs_on!r} is not a GitHub-hosted image "
                "(a self-hosted runner must be verified >= 2.327.1 for Node 24 actions first)"
            )
        for step in cfg.get("steps") or []:
            uses = str(step.get("uses") or "")
            if not uses or uses.startswith(("actions/", "./")):
                continue
            if not _FULL_SHA_USES.match(uses):
                violations.append(f"{wf_name}:{job_id} uses {uses} not pinned to a full 40-hex commit SHA")
            elif not re.search(rf"uses:[ \t]*{re.escape(uses)}[ \t]+#[ \t]*v\d+\.\d+\.\d+\b", raw_text):
                violations.append(f"{wf_name}:{job_id} uses {uses} lacks a '# vX.Y.Z' reviewed-release comment")
    return violations


def _nightly_workflow() -> tuple[dict, str]:
    raw = (REPO_ROOT / ".github" / "workflows" / "nightly.yml").read_text(encoding="utf-8")
    return yaml.safe_load(raw), raw


def test_write_jobs_pin_third_party_actions_to_reviewed_sha_on_github_hosted_runners() -> None:
    wf_dir = REPO_ROOT / ".github" / "workflows"
    violations: list[str] = []
    for wf_name, job_ids in SHA_PINNED_WRITE_JOBS.items():
        raw = (wf_dir / wf_name).read_text(encoding="utf-8")
        violations.extend(_write_job_supply_chain_violations(wf_name, yaml.safe_load(raw), raw, job_ids))
    assert not violations, "\n".join(violations)
    # Every pinned job must hold write scopes per the least-privilege allowlist (no dead entries).
    for wf_name, job_ids in SHA_PINNED_WRITE_JOBS.items():
        for job_id in job_ids:
            scopes = ALLOWED_ELEVATED_JOB_PERMISSIONS[wf_name][job_id]
            assert "write" in scopes.values(), f"{wf_name}:{job_id} holds no write scope: {scopes}"
    _, nightly_raw = _nightly_workflow()
    assert re.search(r"uses: peter-evans/create-pull-request@[0-9a-f]{40} # v8\.\d+\.\d+\n", nightly_raw)


_CPR_STEP = "Open baseline ratchet PR (never auto-merged)"


def _with_cpr_uses(data: dict, raw: str, new_ref: str, comment: str | None) -> tuple[dict, str]:
    data = copy.deepcopy(data)
    step = next(st for st in data["jobs"]["ratchet-propose"]["steps"] if st.get("name") == _CPR_STEP)
    old = step["uses"]
    step["uses"] = new_ref
    line = re.search(rf"uses: {re.escape(old)}[^\n]*", raw)
    assert line, old
    new_line = f"uses: {new_ref}" + (f" # {comment}" if comment else "")
    return data, raw[: line.start()] + new_line + raw[line.end():]


@pytest.mark.parametrize(
    ("new_ref", "comment", "needle"),
    [
        ("peter-evans/create-pull-request@v8", None, "not pinned to a full 40-hex commit SHA"),
        ("peter-evans/create-pull-request@v8.1.5", None, "not pinned to a full 40-hex commit SHA"),
        ("peter-evans/create-pull-request@e5b5aa8", "v8.1.5", "not pinned to a full 40-hex commit SHA"),
        ("peter-evans/create-pull-request@main", None, "not pinned to a full 40-hex commit SHA"),
        (
            "peter-evans/create-pull-request@E5B5AA8E18F676760A46CA8F5678522165749F77",
            "v8.1.5",
            "not pinned to a full 40-hex commit SHA",
        ),
        (
            "peter-evans/create-pull-request@e5b5aa8e18f676760a46ca8f5678522165749f77",
            None,
            "reviewed-release comment",
        ),
        (
            "peter-evans/create-pull-request@e5b5aa8e18f676760a46ca8f5678522165749f77",
            "v8",
            "reviewed-release comment",
        ),
    ],
)
def test_write_job_supply_chain_gate_rejects_movable_or_unlabelled_refs(
    new_ref: str, comment: str | None, needle: str
) -> None:
    data, raw = _with_cpr_uses(*_nightly_workflow(), new_ref, comment)
    violations = _write_job_supply_chain_violations("nightly.yml", data, raw, ("ratchet-propose",))
    assert any("ratchet-propose" in v and needle in v for v in violations), violations


@pytest.mark.parametrize(
    "runs_on",
    [["self-hosted", "linux"], "self-hosted", "hark/8c16g", "${{ matrix.os }}", None],
)
def test_write_job_supply_chain_gate_rejects_unverified_runners(runs_on) -> None:
    data, raw = _nightly_workflow()
    data["jobs"]["ratchet-propose"]["runs-on"] = runs_on
    violations = _write_job_supply_chain_violations("nightly.yml", data, raw, ("ratchet-propose",))
    assert any("not a GitHub-hosted image" in v for v in violations), violations


def test_write_job_supply_chain_gate_accepts_reviewed_pins_and_flags_stale_jobs() -> None:
    data, raw = _nightly_workflow()
    assert _write_job_supply_chain_violations("nightly.yml", data, raw, ("ratchet-propose",)) == []
    # Another reviewed full-SHA pin with its release comment is accepted on an allowed hosted label.
    pinned, pinned_raw = _with_cpr_uses(
        data, raw, "peter-evans/create-pull-request@98357b18bf14b5342f975ff684046ec3b2a07725", "v8.0.0"
    )
    pinned["jobs"]["ratchet-propose"]["runs-on"] = ["ubuntu-24.04"]
    assert _write_job_supply_chain_violations("nightly.yml", pinned, pinned_raw, ("ratchet-propose",)) == []
    # First-party actions/* on major tags stay out of scope.
    assert any(
        str(st.get("uses", "")).startswith("actions/checkout@v") for st in data["jobs"]["ratchet-propose"]["steps"]
    )
    assert any(
        "no longer exists" in v for v in _write_job_supply_chain_violations("nightly.yml", data, raw, ("gone-job",))
    )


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

    # Verify future --bump and --sync-release-sha256 compatibility on a sandboxed repo copy.
    # Derive the file list from sync_versions.ALL_MANAGED_FILES so newly managed manifests
    # can never silently drift out of sync with this test sandbox.
    import importlib.util

    sv_spec = importlib.util.spec_from_file_location(
        "cadpeek_sync_versions", REPO_ROOT / "scripts" / "ci" / "sync_versions.py"
    )
    assert sv_spec is not None and sv_spec.loader is not None
    sv_mod = importlib.util.module_from_spec(sv_spec)
    sv_spec.loader.exec_module(sv_mod)

    sandbox = tmp_path / "repo"
    for rel in ("scripts/ci/sync_versions.py", *sv_mod.ALL_MANAGED_FILES):
        dst = sandbox / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(REPO_ROOT / rel, dst)

    bump_res = subprocess.run(
        [sys.executable, str(sandbox / "scripts" / "ci" / "sync_versions.py"), "--bump", "99.0.0"],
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
        sums_lines.append(f"{digest}  maiyulao-cad-v99.0.0-{t}.{ext}")
    sums_lines.append(f"{'a' * 64}  maiyulao-cad-99.0.0.mcpb")
    sums_file = tmp_path / "SHA256SUMS.txt"
    sums_file.write_text("\n".join(sums_lines) + "\n", encoding="utf-8")

    sync_res = subprocess.run(
        [
            sys.executable,
            str(sandbox / "scripts" / "ci" / "sync_versions.py"),
            "--sync-release-sha256",
            str(sums_file),
            "--version",
            "99.0.0",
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
