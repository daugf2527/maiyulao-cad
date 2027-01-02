"""Hermetic tests for the release workflow's Homebrew tap sync job.

They run the job's own gate and push scripts against a local Formula, a local
SHA256SUMS.txt and a local bare "tap" repository; nothing is published.
"""
from __future__ import annotations

import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess

import pytest
import yaml


ROOT = Path(__file__).resolve().parents[1]
JOB = "sync-homebrew-tap"
FORMULA_REPO = "daugf2527/maiyulao-cad"
VERSION = "14.0.0"
TAG = f"v{VERSION}"
BREW_TARGETS = ["darwin-arm64", "darwin-x86_64", "linux-aarch64", "linux-x86_64"]
SHA40 = re.compile(r"^[^@\s]+@[0-9a-f]{40}(\s|$)")

pytestmark = pytest.mark.skipif(
    not all(shutil.which(tool) for tool in ("bash", "awk", "git", "sed")),
    reason="release steps require bash, awk, sed and git",
)


@pytest.fixture(scope="module")
def job():
    workflow = yaml.safe_load((ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8"))
    return workflow["jobs"][JOB]


def step(job, step_id):
    return next(s for s in job["steps"] if s.get("id") == step_id)


def asset(target, tag=TAG):
    return f"maiyulao-cad-{tag}-{target}.tar.gz"


def digest(target, tag=TAG):
    return hashlib.sha256(f"{tag}/{target}".encode()).hexdigest()


def formula(version=VERSION, tag=TAG, repo=FORMULA_REPO, sha=digest, extra=""):
    blocks = "\n".join(
        f'    url "https://github.com/{repo}/releases/download/{tag}/{asset(t, tag)}"\n'
        f'    sha256 "{sha(t)}"'
        for t in BREW_TARGETS
    )
    return f'class MaiyulaoCad < Formula\n  version "{version}"\n{extra}{blocks}\nend\n'


def sums(rows=None):
    rows = rows if rows is not None else [f"{digest(t)}  {asset(t)}" for t in BREW_TARGETS]
    return "".join(f"{row}\n" for row in rows + [f"{'0' * 64}  maiyulao-cad-{VERSION}.mcpb"])


def git(cwd, *args):
    return subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True).stdout.strip()


def run(script, cwd, **env):
    output = Path(cwd) / "github-output"
    process = subprocess.run(
        # The job declares `shell: bash`, which GitHub runs as below.
        ["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", script],
        cwd=cwd,
        env={"PATH": os.environ["PATH"], "HOME": str(cwd), "GIT_CONFIG_NOSYSTEM": "1",
             "TAG": TAG, "GITHUB_OUTPUT": str(output), **env},
        capture_output=True,
        text=True,
        check=False,
        timeout=60,
    )
    assert process.returncode == 0, process.stderr or process.stdout
    lines = output.read_text().splitlines() if output.exists() else []
    return lines, process.stdout


def run_gate(job, tmp_path, formula_text, sums_text, **env):
    if formula_text is not None:
        (tmp_path / "Formula").mkdir(exist_ok=True)
        (tmp_path / "Formula" / "maiyulao-cad.rb").write_text(formula_text)
    if sums_text is not None:
        (tmp_path / "SHA256SUMS.txt").write_text(sums_text)
    runner_temp = tmp_path / "runner-temp"
    runner_temp.mkdir(exist_ok=True)
    gate = step(job, "gate")
    base = {k: v for k, v in gate["env"].items() if "${{" not in str(v)}
    base.update(RENDERED="success", TAP_TOKEN_SET="true", RUNNER_TEMP=str(runner_temp))
    base.update(env)
    lines, stdout = run(gate["run"], tmp_path, **base)
    return lines, stdout, runner_temp / "maiyulao-cad.rb"


def test_gate_accepts_formula_rendered_for_this_tag(job, tmp_path):
    lines, _, staged = run_gate(job, tmp_path, formula(), sums())
    assert lines == ["proceed=true"]
    assert staged.read_text() == formula()


def test_gate_accepts_uppercase_and_binary_checksum_rows(job, tmp_path):
    rows = [f"{digest(t).upper()} *{asset(t)}" for t in BREW_TARGETS]
    lines, _, _ = run_gate(job, tmp_path, formula(), sums(rows))
    assert lines == ["proceed=true"]


@pytest.mark.parametrize(
    ("formula_text", "sums_text"),
    [
        pytest.param(formula(version="14.0.1"), sums(), id="version_from_moved_main"),
        pytest.param(formula(tag="v13.9.0"), sums(), id="urls_still_on_previous_tag"),
        pytest.param(formula(repo="someone/fork"), sums(), id="urls_on_other_repo"),
        pytest.param(formula(sha=lambda t: "a" * 64), sums(), id="checksum_mismatch"),
        pytest.param(formula(), sums([f"{digest(t)}  {asset(t)}" for t in BREW_TARGETS[1:]]), id="missing_sums_row"),
        pytest.param(formula(), sums([f"{digest(t)}  {asset(t)}" for t in BREW_TARGETS] + [f"{'b' * 64}  {asset('linux-x86_64')}"]),
                     id="ambiguous_sums_row"),
        pytest.param(formula(extra='  version "13.9.0"\n'), sums(), id="second_version_line"),
        pytest.param("class MaiyulaoCad < Formula\nend\n", sums(), id="formula_without_urls"),
        pytest.param(formula(), None, id="no_sums_file"),
        pytest.param(None, sums(), id="no_formula"),
    ],
)
def test_gate_rejects_formula_that_does_not_match_the_tag(job, tmp_path, formula_text, sums_text):
    lines, stdout, staged = run_gate(job, tmp_path, formula_text, sums_text)
    assert lines == ["proceed=false"]
    assert "::warning::" in stdout
    assert not staged.exists()


@pytest.mark.parametrize(
    "tag", ["v14.1.0-rc.1", "v14.1.0-beta", "v14.1.0-rc.1+build.7"]
)
def test_gate_skips_prerelease_tags_with_notice(job, tmp_path, tag):
    version = tag[1:]
    lines, stdout, staged = run_gate(job, tmp_path, formula(version=version, tag=tag), sums(), TAG=tag)
    assert lines == ["proceed=false"]
    assert f"::notice::{tag} is a prerelease" in stdout
    assert not staged.exists()


def test_gate_treats_build_metadata_as_stable(job, tmp_path):
    # `+build` is not a prerelease marker: the gate still checks the Formula
    # (and here rejects it, since the Formula is for the plain tag).
    lines, stdout, _ = run_gate(job, tmp_path, formula(), sums(), TAG=f"{TAG}+build.7")
    assert lines == ["proceed=false"]
    assert "prerelease" not in stdout
    assert "::warning::Rendered Formula does not match" in stdout


@pytest.mark.parametrize(
    "env", [pytest.param({"TAP_TOKEN_SET": "false"}, id="no_token"), pytest.param({"RENDERED": "failure"}, id="render_failed")]
)
def test_gate_skips_with_warning(job, tmp_path, env):
    lines, stdout, staged = run_gate(job, tmp_path, formula(), sums(), **env)
    assert lines == ["proceed=false"]
    assert "::warning::" in stdout
    assert not staged.exists()


@pytest.fixture
def tap(tmp_path):
    """A bare tap remote, its checkout, the repo's scripts/ci, and a staged Formula."""
    remote = tmp_path / "tap.git"
    git(tmp_path, "init", "-q", "--bare", "-b", "main", str(remote))
    seed = tmp_path / "seed"
    git(tmp_path, "clone", "-q", str(remote), str(seed))
    for key, value in (("user.name", "t"), ("user.email", "t@example.com")):
        git(seed, "config", key, value)
    (seed / "README.md").write_text("tap\n")
    git(seed, "add", "README.md")
    git(seed, "commit", "-q", "-m", "init")
    git(seed, "push", "-q", "origin", "HEAD:main")
    work = tmp_path / "work"
    (work / "scripts").mkdir(parents=True)
    shutil.copytree(ROOT / "scripts" / "ci", work / "scripts" / "ci")
    git(work, "clone", "-q", str(remote), "homebrew-tap")
    runner_temp = tmp_path / "runner-temp"
    runner_temp.mkdir()
    (runner_temp / "maiyulao-cad.rb").write_text(formula())
    return {"remote": remote, "seed": seed, "work": work, "runner_temp": runner_temp}


def seed_commit(tap, path, text, message):
    seed = tap["seed"]
    git(seed, "pull", "-q", "--rebase", "origin", "main")
    (seed / path).parent.mkdir(parents=True, exist_ok=True)
    (seed / path).write_text(text)
    git(seed, "add", path)
    git(seed, "commit", "-q", "-m", message)
    git(seed, "push", "-q", "origin", "HEAD:main")


def run_push(job, tap):
    push = step(job, "push")
    env = {k: v for k, v in push["env"].items() if "${{" not in str(v)}
    _, stdout = run(push["run"], tap["work"], RUNNER_TEMP=str(tap["runner_temp"]), **env)
    return stdout


def remote_formula(tap):
    return git(tap["remote"], "show", "main:Formula/maiyulao-cad.rb") + "\n"


def remote_log(tap):
    return git(tap["remote"], "log", "--format=%s", "main").splitlines()


def test_push_adds_formula_the_tap_never_had(job, tap):
    stdout = run_push(job, tap)
    assert "synced" in stdout
    assert remote_formula(tap) == formula()
    assert remote_log(tap) == [f"maiyulao-cad {TAG}", "init"]


def test_push_is_a_no_op_when_tap_already_matches(job, tap):
    seed_commit(tap, "Formula/maiyulao-cad.rb", formula(), "same")
    git(tap["work"] / "homebrew-tap", "pull", "-q", "origin", "main")
    stdout = run_push(job, tap)
    assert "already matches" in stdout
    assert remote_log(tap) == ["same", "init"]


def test_push_updates_an_older_or_prerelease_formula(job, tap):
    seed_commit(tap, "Formula/maiyulao-cad.rb", formula(version=f"{VERSION}-rc.1"), "rc")
    git(tap["work"] / "homebrew-tap", "pull", "-q", "origin", "main")
    run_push(job, tap)
    assert remote_formula(tap) == formula()


def test_push_never_rolls_the_tap_back(job, tap):
    newer = formula(version="14.1.0", tag="v14.1.0")
    seed_commit(tap, "Formula/maiyulao-cad.rb", newer, "newer")
    git(tap["work"] / "homebrew-tap", "pull", "-q", "origin", "main")
    stdout = run_push(job, tap)
    assert "::warning::" in stdout and "14.1.0" in stdout
    assert remote_formula(tap) == newer
    assert remote_log(tap) == ["newer", "init"]


def test_push_rebases_when_the_tap_moved(job, tap):
    seed_commit(tap, "Formula/other.rb", "class Other < Formula\nend\n", "other")
    run_push(job, tap)
    assert remote_formula(tap) == formula()
    assert remote_log(tap) == [f"maiyulao-cad {TAG}", "other", "init"]


def test_push_rejection_warns_without_failing(job, tap):
    pushes = tap["remote"].parent / "pushes.log"
    hook = tap["remote"] / "hooks" / "pre-receive"
    hook.write_text(f"#!/bin/sh\necho push >> '{pushes}'\nexit 1\n")
    hook.chmod(0o755)
    stdout = run_push(job, tap)
    assert "::warning::Tap push" in stdout and "after 3 attempt(s)" in stdout
    assert remote_log(tap) == ["init"]
    # Three pushes, and a rebase only between them, never after the last one.
    assert pushes.read_text().splitlines() == ["push"] * 3
    assert re.findall(r"Attempt (\d): tap push rejected; rebasing", stdout) == ["1", "2"]


def test_unexpected_step_failures_only_warn(job):
    # A failing cp / git commit inside gate or push must not turn the release red.
    for step_id in ("gate", "push"):
        assert step(job, step_id)["continue-on-error"] is True, step_id
    warn = next(s for s in job["steps"] if s.get("name") == "Warn when a tap sync step failed unexpectedly")
    assert warn["if"] == "${{ steps.gate.outcome == 'failure' || steps.push.outcome == 'failure' }}"
    assert "::warning::" in warn["run"] and "secrets." not in yaml.safe_dump(warn)
    ids = [s.get("id") for s in job["steps"]]
    assert job["steps"].index(warn) > ids.index("push")


def test_job_binds_to_release_commit_and_pins_actions(job):
    assert set(job["needs"]) == {"release-target", "publish-github-release"}
    assert "!inputs.skip_macos" in job["if"] and "!inputs.python_only" in job["if"]
    assert job["permissions"] == {"contents": "read"}
    uses = [s["uses"] for s in job["steps"] if "uses" in s]
    assert uses and all(SHA40.match(u) for u in uses), uses
    source = job["steps"][0]
    assert source["with"]["ref"] == "${{ needs.release-target.outputs.sha }}"
    assert source["with"]["persist-credentials"] is False
    tap_checkout = step(job, "tap")
    assert tap_checkout["with"]["repository"] == "daugf2527/homebrew-tap"
    assert tap_checkout["with"]["token"] == "${{ secrets.HOMEBREW_TAP_TOKEN }}"


def test_tap_token_never_reaches_a_script_or_url(job):
    token_expr = re.compile(r"secrets\.HOMEBREW_TAP_TOKEN\s*}}")
    for s in job["steps"]:
        name = s.get("name") or s.get("id") or s.get("uses")
        # No script may expand any secret inline; secrets only enter through env/with.
        assert "secrets." not in s.get("run", ""), name
        assert "x-access-token" not in yaml.safe_dump(s), name
        # In env, the token may only appear inside the `!= ''` presence check, never as its value.
        for key, value in (s.get("env") or {}).items():
            assert not token_expr.search(str(value)), (name, key)
        if s.get("id") != "tap":
            assert "HOMEBREW_TAP_TOKEN" not in yaml.safe_dump(s.get("with") or {}), name
    assert step(job, "gate")["env"]["TAP_TOKEN_SET"] == "${{ secrets.HOMEBREW_TAP_TOKEN != '' }}"


def test_push_rebase_conflict_warns_without_failing(job, tap):
    # The tap gains a different Formula after our checkout: the push is rejected
    # and the rebase conflicts on Formula/maiyulao-cad.rb.
    upstream = formula(version="13.9.0", tag="v13.9.0")
    seed_commit(tap, "Formula/maiyulao-cad.rb", upstream, "upstream edit")
    stdout = run_push(job, tap)
    assert "::warning::" in stdout and "conflicted" in stdout and TAG in stdout
    assert "after 3 attempt(s)" not in stdout
    assert remote_formula(tap) == upstream
    assert remote_log(tap) == ["upstream edit", "init"]
    assert not (tap["work"] / "homebrew-tap" / ".git" / "rebase-merge").exists()


# --- Render (sync_versions.py --sync-release-sha256) -> gate, end to end ------


@pytest.fixture
def sync_versions(tmp_path, monkeypatch):
    """scripts/ci/sync_versions.py pointed at a scratch copy of every file it manages."""
    import importlib
    import sys

    monkeypatch.syspath_prepend(str(ROOT / "scripts" / "ci"))
    module = importlib.import_module("sync_versions")
    for rel in module.ALL_MANAGED_FILES:
        (tmp_path / rel).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / rel, tmp_path / rel)
    monkeypatch.setattr(module, "REPO", tmp_path)
    yield module
    sys.modules.pop("sync_versions", None)


def release_sums(module, tmp_path, version):
    """Write a SHA256SUMS.txt covering every asset a release of `version` publishes."""
    names = [f"maiyulao-cad-v{version}-{t}.{e}" for t, e in module.release_targets(version, module.ALL_TARGETS)]
    names.append(f"maiyulao-cad-{version}.mcpb")
    path = tmp_path / "SHA256SUMS.txt"
    path.write_text("".join(f"{hashlib.sha256(n.encode()).hexdigest()}  {n}\n" for n in names))
    return path


def render(module, tmp_path, version):
    assert module.bump_tier_a(version, force=True) == 0
    return module.sync_release_sha256(release_sums(module, tmp_path, version), version)


def test_stable_tag_after_an_rc_renders_and_passes_the_gate(job, tmp_path, sync_versions):
    # sync-back has no prerelease filter, so main's Formula can sit on an rc
    # when the next stable tag is cut from it.
    assert render(sync_versions, tmp_path, "14.1.0-rc.1") == 0
    rc_formula = (tmp_path / "Formula" / "maiyulao-cad.rb").read_text()
    assert "/v14.1.0-rc.1/maiyulao-cad-v14.1.0-rc.1-darwin-arm64.tar.gz" in rc_formula

    assert render(sync_versions, tmp_path, "14.1.0") == 0
    text = (tmp_path / "Formula" / "maiyulao-cad.rb").read_text()
    assert "rc.1" not in text
    for target in BREW_TARGETS:
        name = f"maiyulao-cad-v14.1.0-{target}.tar.gz"
        assert f"/releases/download/v14.1.0/{name}" in text
        assert hashlib.sha256(name.encode()).hexdigest() in text

    lines, stdout, staged = run_gate(job, tmp_path, None, None, TAG="v14.1.0")
    assert lines == ["proceed=true"], stdout
    assert staged.read_text() == text


@pytest.mark.parametrize("version", ["14.1.0-rc.2", "14.1.0+build.7", "14.1.0-0.3.7-x"])
def test_render_rewrites_every_url_for_suffixed_versions(tmp_path, sync_versions, version):
    assert render(sync_versions, tmp_path, "14.1.0-rc.1") == 0
    assert render(sync_versions, tmp_path, version) == 0
    urls = re.findall(r'url "([^"]+)"', (tmp_path / "Formula" / "maiyulao-cad.rb").read_text())
    assert len(urls) == len(BREW_TARGETS)
    assert all(f"/v{version}/maiyulao-cad-v{version}-" in u for u in urls), urls


def test_render_fails_instead_of_half_updating_the_formula(tmp_path, sync_versions):
    rb = tmp_path / "Formula" / "maiyulao-cad.rb"
    # A URL block the renderer cannot recognise (here: another repo) must not
    # leave a Formula whose version moved while its URLs stayed behind.
    original = rb.read_text().replace("daugf2527/maiyulao-cad/releases", "someone/fork/releases", 1)
    rb.write_text(original)
    sync_versions.bump_tier_a("14.1.0", force=True)  # its Tier-B check already flags the Formula
    assert sync_versions.sync_release_sha256(release_sums(sync_versions, tmp_path, "14.1.0"), "14.1.0") == 1
    assert rb.read_text() == original
