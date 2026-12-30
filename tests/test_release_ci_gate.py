"""Offline CLI tests of the exact-SHA release CI gate (no GitHub writes)."""
from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import shutil
import tempfile
import unittest

import yaml

SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "ci" / "release_ci_gate.py"
REPO = "example/cad"
SHA = "a" * 40


def run_record(number: int = 1, attempt: int = 1, **changes: object) -> dict:
    return {
        "id": number + 100,
        "run_number": number,
        "run_attempt": attempt,
        "repository": {"full_name": REPO},
        "head_repository": {"full_name": REPO},
        "path": ".github/workflows/ci.yml",
        "event": "push",
        "head_branch": "main",
        "head_sha": SHA,
        "status": "completed",
        "conclusion": "success",
        **changes,
    }


def page(*runs: dict, count: int | None = None) -> dict:
    return {"total_count": len(runs) if count is None else count, "workflow_runs": runs}


@unittest.skipUnless(os.name == "posix", "Tests the Ubuntu release runner executable gh stub")
class TestMainCIGate(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.payload = self.root / "workflow-runs.json"
        fake_gh = self.root / "gh"
        # A local fake of the CLI's transport, not of the gate or its parser.
        # It enforces the exact workflow/event/branch/SHA and pagination query.
        fake_gh.write_text(
            f"#!{sys.executable}\n"
            "import os, sys\n"
            "from pathlib import Path\n"
            "assert sys.argv[1:] == ["
            "'api', '--method', 'GET', '--paginate', "
            f"'repos/{REPO}/actions/workflows/ci.yml/runs"
            f"?branch=main&event=push&head_sha={SHA}&per_page=100']\n"
            "print(Path(os.environ['TEST_PAGES']).read_text())\n"
            "sys.exit(int(os.environ['TEST_GH_EXIT']))\n",
            encoding="utf-8",
        )
        fake_gh.chmod(0o755)

    def check(self, pages: object, *, exit_code: int = 0, raw: bool = False) -> subprocess.CompletedProcess:
        # Model gh --paginate: concatenated page objects, not a slurped array.
        content = pages if raw else "".join(json.dumps(item) for item in pages)
        self.payload.write_text(content, encoding="utf-8")
        env = {
            **os.environ,
            "PATH": f"{self.root}{os.pathsep}{os.environ['PATH']}",
            "TEST_PAGES": str(self.payload),
            "TEST_GH_EXIT": str(exit_code),
        }
        return subprocess.run(
            [sys.executable, str(SCRIPT), "check", "--repo", REPO, "--sha", SHA],
            env=env, text=True, capture_output=True, timeout=10,
        )

    def test_latest_run_and_current_attempt(self) -> None:
        failed = run_record(10, conclusion="failure")
        # A rerun has the same logical run number and ID, but a new attempt.
        succeeded = run_record(11, 2)
        result = self.check([page(succeeded, count=2), page(failed, count=2)])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("completed/failure", result.stdout)
        self.assertIn("/runs/110/attempts/1", result.stdout)
        self.assertIn("/runs/111/attempts/2", result.stdout)
        self.assertIn("run 111, attempt 2", result.stdout)

    def test_newer_unsuccessful_run_blocks_even_old_rerun_success(self) -> None:
        old_success = run_record(10, 3)
        states = [
            ("queued", None), ("in_progress", None), ("waiting", None),
            ("requested", None), ("pending", None),
            ("completed", "failure"), ("completed", "cancelled"),
            ("completed", "neutral"), ("completed", "skipped"),
            ("completed", "stale"), ("completed", "timed_out"),
            ("completed", "action_required"), ("completed", None),
        ]
        for status, conclusion in states:
            with self.subTest(status=status, conclusion=conclusion):
                result = self.check([
                    page(run_record(11, status=status, conclusion=conclusion), old_success),
                ])
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(f"{status}/{conclusion or 'none'}", result.stderr)
                self.assertIn(SHA, result.stderr)

    def test_missing_ci_and_unavailable_api(self) -> None:
        cases = [
            ([page()], 0, False, "No main push CI"),
            ([page(run_record())], 1, False, "Main CI lookup failed"),
            ("API returned invalid JSON", 0, True, "Invalid JSON"),
            (json.dumps(page(run_record())) + "{", 0, True, "Invalid JSON"),
            ([], 0, False, "Missing workflow run response pages"),
            ([{"message": "rate limit"}], 0, False, "Malformed workflow run response"),
        ]
        for pages, exit_code, raw, expected in cases:
            with self.subTest(expected=expected):
                result = self.check(pages, exit_code=exit_code, raw=raw)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(expected, result.stderr)
                self.assertIn(SHA, result.stderr)
                self.assertIn("rerun main push CI", result.stderr)

    def test_documented_main_workflow_path_forms(self) -> None:
        path = ".github/workflows/ci.yml"
        for candidate in (
            path, f"{path}@main", f"{path}@refs/heads/main",
            f"{REPO}/{path}@main", f"{REPO.upper()}/{path}@refs/heads/main",
        ):
            with self.subTest(path=candidate):
                result = self.check([page(run_record(path=candidate))])
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_wrong_provenance_cannot_be_green(self) -> None:
        for change in (
            {"head_sha": "b" * 40}, {"head_branch": "other"}, {"event": "pull_request"},
            {"event": "workflow_dispatch"}, {"path": ".github/workflows/release.yml"},
            {"path": ".github/workflows/ci.yml@dev"},
            {"path": ".github/workflows/ci.yml@refs/heads/dev"},
            {"path": ".github/workflows/ci.yml@refs/tags/main"},
            {"path": ".github/workflows/release.yml@main"},
            {"path": ".github/workflows/ci.yml.bak@main"},
            {"path": ".github/workflows/CI.yml@main"},
            {"path": "fork/cad/.github/workflows/ci.yml@main"},
            {"path": f"{REPO}/.github/workflows/ci.yml@refs/heads/dev"},
            {"repository": {"full_name": "fork/cad"}},
            {"head_repository": {"full_name": "fork/cad"}},
            {"head_repository": None},
        ):
            with self.subTest(change=change):
                result = self.check([page(run_record(**change))])
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("Unexpected", result.stderr)

    def test_incomplete_or_ambiguous_history_cannot_be_green(self) -> None:
        good = run_record()
        cases = [
            ([page(good, count=2)], "Incomplete"),
            ([page(good, count=1), page(run_record(2), count=2)], "count changed"),
            ([page(good, good)], "Duplicate"),
            ([page(good, run_record(2, id=good["id"]))], "Duplicate"),
            ([page(good, run_record(1, id=999))], "Duplicate"),
            ([page(run_record(run_attempt=0))], "Malformed workflow run"),
            ([page(run_record(run_number=True))], "Malformed workflow run"),
            ([page(run_record(status="unknown"))], "Unrecognized workflow run status"),
            ([page(run_record(conclusion=[]))], "Unrecognized workflow run conclusion"),
        ]
        for pages, expected in cases:
            with self.subTest(expected=expected, pages=pages):
                result = self.check(pages)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(expected, result.stderr)


class TestResolveTag(unittest.TestCase):
    def git(self, directory: Path, *args: str) -> str:
        return subprocess.run(
            ["git", "-C", str(directory), *args],
            text=True, check=True, capture_output=True, timeout=15,
        ).stdout.strip()

    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.remote = self.root / "remote"
        self.local = self.root / "local"
        self.remote.mkdir()
        self.git(self.remote, "init", "-b", "main")
        self.git(self.remote, "config", "user.email", "test@example.invalid")
        self.git(self.remote, "config", "user.name", "CI Gate Test")
        self.git(self.remote, "commit", "--allow-empty", "-m", "tagged commit")
        self.first = self.git(self.remote, "rev-parse", "HEAD")
        self.git(self.remote, "tag", "v1.0.0")
        self.git(self.remote, "tag", "v1.0.0+build")
        self.git(self.remote, "tag", "-a", "v1.0.1", "-m", "annotated")
        # Historical tag has no gate script; its workflow-revision checkout does.
        control = self.remote / "scripts" / "ci" / SCRIPT.name
        control.parent.mkdir(parents=True)
        control.write_bytes(SCRIPT.read_bytes())
        self.git(self.remote, "add", "scripts")
        self.git(self.remote, "commit", "-m", "newer workflow control")
        self.second = self.git(self.remote, "rev-parse", "HEAD")
        self.git(self.remote, "branch", "v1.0.0")
        self.git(self.remote, "branch", "v1.0.2")
        self.git(self.root, "clone", "--no-tags", "--depth=1", self.remote.as_uri(), str(self.local))

    def resolve(self, tag: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, str(SCRIPT), "resolve-tag", "--tag", tag],
            cwd=self.local, text=True, capture_output=True, timeout=15,
        )

    def test_lightweight_and_annotated_remote_tags_not_main_or_matching_branch(self) -> None:
        for tag in ("v1.0.0", "v1.0.1", "v1.0.0+build"):
            with self.subTest(tag=tag):
                result = self.resolve(tag)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip(), self.first)
                self.assertNotEqual(result.stdout.strip(), self.second)

    def test_missing_tag_does_not_fall_back_to_branch(self) -> None:
        result = self.resolve("v1.0.2")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Fetch release tag v1.0.2 failed", result.stderr)
        self.assertNotEqual(self.resolve("main").returncode, 0)

    def test_remote_tag_movement_detectable_even_with_stale_local_tag(self) -> None:
        self.assertEqual(self.resolve("v1.0.0").stdout.strip(), self.first)
        self.git(self.local, "tag", "v1.0.0", self.first)
        self.git(self.remote, "tag", "-f", "v1.0.0", self.second)
        result = self.resolve("v1.0.0")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), self.second)

    def test_tag_must_peel_to_commit(self) -> None:
        tree = self.git(self.remote, "rev-parse", "HEAD^{tree}")
        self.git(self.remote, "tag", "v1.0.3", tree)
        result = self.resolve("v1.0.3")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("to a commit failed", result.stderr)

    def test_pushed_tag_commit_and_annotated_object_are_both_pinned(self) -> None:
        annotated = self.git(self.remote, "rev-parse", "refs/tags/v1.0.1")
        self.assertNotEqual(annotated, self.first)
        for event_sha, ok in ((self.first, True), (annotated, True), (self.second, False), ("", False)):
            with self.subTest(event_sha=event_sha):
                result = subprocess.run(
                    [sys.executable, str(SCRIPT), "resolve-tag", "--tag", "v1.0.1", "--push-sha", event_sha],
                    cwd=self.local, text=True, capture_output=True, timeout=15,
                )
                self.assertEqual(result.returncode == 0, ok, result.stderr)
                if ok:
                    self.assertEqual(result.stdout.strip(), self.first)

    @unittest.skipUnless(os.name == "posix" and shutil.which("bash"), "Runs the Ubuntu release steps")
    def test_run_actual_workflow_steps_on_an_older_release_without_a_gate_script(self) -> None:
        # Execute the real Bash with an isolated origin and a fake read-only gh.
        jobs, _ = workflow()
        prepare = jobs["release-target"]["steps"][1]["run"]
        verify = jobs["release-ci"]["steps"][1]["run"]
        env = {
            **os.environ, "TAG": "v1.0.1", "GITHUB_SHA": self.first,
            "GITHUB_REPOSITORY": REPO, "GITHUB_ACTOR": "starter",
            "GITHUB_TRIGGERING_ACTOR": "restorer", "GITHUB_RUN_ID": "17", "GITHUB_RUN_ATTEMPT": "2",
            "GITHUB_STEP_SUMMARY": str(self.root / "summary"), "GITHUB_OUTPUT": str(self.root / "output"),
            "PATH": f"{self.root}{os.pathsep}{os.environ['PATH']}",
            "TEST_GH_CALLS": str(self.root / "calls"), "TEST_PAYLOAD": str(self.root / "payload"),
        }
        endpoint = f"repos/{REPO}/actions/workflows/ci.yml/runs?branch=main&event=push&head_sha={self.first}&per_page=100"
        gh = self.root / "gh"
        gh.write_text(
            f"#!{sys.executable}\nimport os, sys\nfrom pathlib import Path\n"
            f"assert sys.argv[1:] == {['api', '--method', 'GET', '--paginate', endpoint]!r}\n"
            "with Path(os.environ['TEST_GH_CALLS']).open('a') as log: log.write('read\\n')\n"
            "print(Path(os.environ['TEST_PAYLOAD']).read_text())\n",
            encoding="utf-8",
        )
        gh.chmod(0o755)

        def step(script: str, **overrides: str) -> subprocess.CompletedProcess:
            return subprocess.run(["bash", "-euo", "pipefail", "-c", script], cwd=self.local,
                                  text=True, capture_output=True, env={**env, **overrides}, timeout=15)

        def set_result(**fields: object) -> None:
            (self.root / "payload").write_text(json.dumps(page(run_record(head_sha=self.first, **fields))),
                                               encoding="utf-8")

        set_result()
        for event in ("push", "workflow_dispatch"):
            with self.subTest(event=event):
                prep = step(prepare, GITHUB_EVENT_NAME=event, GITHUB_SHA=self.first if event == "push" else self.second)
                self.assertEqual(prep.returncode, 0, prep.stderr)
                self.assertEqual((self.root / "output").read_text().splitlines()[-1], f"sha={self.first}")
                checked = step(verify, GITHUB_EVENT_NAME=event, TARGET_SHA=self.first, CI_GATE_SKIP="false")
                self.assertEqual(checked.returncode, 0, checked.stderr)
        self.assertFalse((self.root / "summary").exists())
        self.assertNotEqual(step(prepare, GITHUB_EVENT_NAME="push", GITHUB_SHA=self.second).returncode, 0)
        env.update(GITHUB_EVENT_NAME="workflow_dispatch", TARGET_SHA=self.first)
        set_result(conclusion="failure")
        # Dispatch remains strict without opt-in, even if a reason was supplied.
        rejected = step(verify, CI_GATE_SKIP="false", CI_GATE_SKIP_REASON="old release")
        self.assertNotEqual(rejected.returncode, 0)
        self.assertIn("completed/failure", rejected.stderr)
        self.assertIn(self.first, rejected.stderr)

        reason = "historical rebuild\n::notice::not a command\r\n```\n##[warning]\u2028<details>补发理由"
        env.update(CI_GATE_SKIP="true", CI_GATE_SKIP_REASON=reason)
        for override in ({"CI_GATE_SKIP_REASON": " \t\n"}, {"GITHUB_EVENT_NAME": "push"},
                         {"GITHUB_EVENT_NAME": "pull_request"}, {"CI_GATE_SKIP": "yes"},
                         {"GITHUB_TRIGGERING_ACTOR": "", "GITHUB_ACTOR": ""}, {"GITHUB_RUN_ID": ""},
                         {"GITHUB_STEP_SUMMARY": str(self.root)}, {"GITHUB_RUN_ATTEMPT": "0"}):
            with self.subTest(override=override):
                self.assertNotEqual(step(verify, **override).returncode, 0)
        self.assertFalse((self.root / "summary").exists())

        approved = step(verify)
        self.assertEqual(approved.returncode, 0, approved.stderr)
        log_line, = approved.stdout.splitlines()
        summary = (self.root / "summary").read_text(encoding="utf-8")
        record, = [line[4:] for line in summary.splitlines() if line.startswith("    ")]
        self.assertTrue(log_line.endswith(record))
        self.assertIn("补发理由", log_line)
        for marker in ("##[", "::notice::", "\u2028"):
            self.assertNotIn(marker, log_line)
        self.assertEqual(json.loads(record), {
            "decision": "skip_ci_gate", "tag": "v1.0.1", "target_sha": self.first,
            "reason": reason, "actor": "restorer", "workflow_actor": "starter",
            "run": f"https://github.com/{REPO}/actions/runs/17/attempts/2",
        })
        wrong_repo = subprocess.run(
            [sys.executable, str(SCRIPT), "verify-release", "--repo", "other/cad", "--tag", "v1.0.1",
             "--sha", self.first], cwd=self.local, env=env, text=True, capture_output=True, timeout=15,
        )
        self.assertNotEqual(wrong_repo.returncode, 0)
        self.assertIn("repository", wrong_repo.stderr)
        self.git(self.remote, "tag", "-f", "v1.0.1", self.second)
        for skip in ("true", "false"):
            moved = step(verify, CI_GATE_SKIP=skip)
            self.assertNotEqual(moved.returncode, 0)
            self.assertIn("moved", moved.stderr)
        self.assertEqual((self.root / "calls").read_text().splitlines(), ["read"] * 3)
        self.assertEqual((self.root / "summary").read_text(encoding="utf-8"), summary)

    @unittest.skipUnless(os.name == "posix" and shutil.which("bash"), "Runs the Ubuntu pre-write guard")
    def test_delayed_publication_rechecks_lightweight_and_annotated_tags(self) -> None:
        jobs, _ = workflow()
        step, = [s for s in jobs["publish-recovered-python"]["steps"] if s.get("name") == "Confirm the staged tag before publication"]
        # No working checkout (the recovery publish runners only download artifacts).
        server = self.root / "server"
        repo = server / "example"
        repo.mkdir(parents=True)
        (repo / "cad.git").symlink_to(self.remote, target_is_directory=True)

        def current(tag: str) -> subprocess.CompletedProcess:
            env = {**os.environ, "GITHUB_SERVER_URL": server.as_uri(), "GITHUB_REPOSITORY": REPO,
                   "TAG": tag, "TARGET_SHA": self.first}
            return subprocess.run(["bash", "-c", step["run"]], cwd=self.root, env=env,
                                  text=True, capture_output=True, timeout=15)

        for tag in ("v1.0.0", "v1.0.1"):
            valid = current(tag)
            self.assertEqual(valid.returncode, 0, valid.stderr)
            self.git(self.remote, "tag", "-f", tag, self.second)
            moved = current(tag)
            self.assertNotEqual(moved.returncode, 0)
            self.assertIn(self.first, moved.stderr)
        deleted = current("v1.0.2")  # only a branch of that name exists
        self.assertNotEqual(deleted.returncode, 0)
        self.assertIn(self.first, deleted.stderr)


def workflow() -> tuple[dict, dict]:
    cfg = yaml.safe_load((SCRIPT.parents[2] / ".github/workflows/release.yml").read_text(encoding="utf-8"))
    return cfg["jobs"], (cfg.get("on") or cfg[True])["workflow_dispatch"]["inputs"]


class TestReleaseEntrances(unittest.TestCase):
    def test_both_routes_publish_only_after_one_read_only_gate(self) -> None:
        jobs, inputs = workflow()
        self.assertIs(inputs["skip_ci_gate"]["default"], False)
        self.assertEqual(inputs["skip_ci_gate"]["type"], "boolean")
        self.assertEqual(inputs["ci_gate_skip_reason"]["default"], "")
        sha = "${{ needs.release-target.outputs.sha }}"
        control = "${{ github.workflow_sha }}"
        for name in ("release-target", "release-ci", "resolve-reuse", "reuse-verified-artifacts"):
            self.assertEqual(jobs[name]["steps"][0]["with"]["ref"], control)
        gate = jobs["release-ci"]
        self.assertEqual(gate["permissions"], {"actions": "read", "contents": "read"})
        self.assertEqual(gate["steps"][1]["env"]["TARGET_SHA"], sha)
        self.assertEqual(gate["steps"][1]["env"]["CI_GATE_SKIP"], "${{ inputs.skip_ci_gate || false }}")
        self.assertEqual(gate["steps"][1]["env"]["CI_GATE_SKIP_REASON"], "${{ inputs.ci_gate_skip_reason }}")
        self.assertNotIn("${{", gate["steps"][1]["run"])
        controls = [j for j, cfg in jobs.items() for st in cfg["steps"]
                    if "release_ci_gate.py verify-release" in st.get("run", "")]
        self.assertEqual(controls, ["release-ci"])
        for name in ("publish-github-release", "publish-recovered-python", "publish-recovered-arm"):
            self.assertIn("release-ci", jobs[name]["needs"])
            self.assertIn("needs.release-ci.result == 'success'", jobs[name]["if"])
        for name, marker in (("publish-recovered-python", "uses: pypa/gh-action-pypi-publish"),
                             ("publish-recovered-arm", "name: Append the verified wheel"),
                             ("publish-github-release", "uses: softprops/action-gh-release")):
            key, value = marker.split(": ", 1)
            steps = jobs[name]["steps"]
            publish, = [i for i, st in enumerate(steps) if st.get(key, "").startswith(value)]
            self.assertEqual(steps[publish - 1]["name"], "Confirm the staged tag before publication")
            self.assertEqual(steps[publish - 1]["env"]["TARGET_SHA"], sha)
            if name == "publish-github-release":
                self.assertEqual(steps[publish]["with"]["target_commitish"], sha)
        self.assertIn("recover-python", jobs["publish-recovered-python"]["needs"])
        self.assertIn("recover-arm-wheel", jobs["publish-recovered-arm"]["needs"])
        for name in (*[n for n in jobs if n.startswith("build-")], "reuse-macos-arm64", "recover-arm-wheel",
                     "publish-github-release", "publish-npm", "publish-crates"):
            with self.subTest(name=name):
                self.assertIn("release-target", jobs[name]["needs"])
                checkout, = [st for st in jobs[name]["steps"] if st.get("uses", "").startswith("actions/checkout@")]
                self.assertEqual(checkout["with"]["ref"], sha)
        for name in ("publish-pypi", "publish-npm", "publish-crates", "sync-back", "publish-mcp-registry",
                     "publish-winget"):
            self.assertIn("publish-github-release", jobs[name]["needs"])
        for name in ("sync-back", "publish-mcp-registry"):
            self.assertEqual(jobs[name]["steps"][0]["with"]["ref"], "main")

    @unittest.skipUnless(os.name == "posix" and shutil.which("bash"), "Runs the Ubuntu pre-write guard")
    def test_remote_ref_parser_requires_exact_unique_valid_rows(self) -> None:
        jobs, _ = workflow()
        guard, = [s for s in jobs["publish-github-release"]["steps"] if s.get("name") == "Confirm the staged tag before publication"]
        ref = "refs/tags/v1.0.0"
        # Legal OIDs can look like zero in awk's numeric notation. A separate
        # row counter, not the numeric truth value of a hash, selects the peel.
        target = "0e" + "1" * 38
        light, annotated, peeled = f"{target}\t{ref}", f"{SHA}\t{ref}", f"{target}\t{ref}^{{}}"
        with tempfile.TemporaryDirectory() as tmp:
            git = Path(tmp) / "git"
            git.write_text("#!/bin/sh\nprintf '%s\\n' \"$STUB_REFS\"\n", encoding="utf-8")
            git.chmod(0o755)
            for rows, ok in (([light], True), ([annotated, peeled], True), ([peeled, annotated], True),
                             ([peeled], False), ([light, light], False), ([annotated, peeled, peeled], False),
                             ([f"bad\t{ref}", peeled], False), ([light, "unexpected"], False)):
                with self.subTest(rows=rows):
                    env = {**os.environ, "GITHUB_SERVER_URL": "https://example.invalid", "GITHUB_REPOSITORY": REPO,
                           "TARGET_SHA": target, "TAG": "v1.0.0", "STUB_REFS": "\n".join(rows),
                           "PATH": f"{tmp}{os.pathsep}{os.environ['PATH']}"}
                    run = subprocess.run(["bash", "-c", guard["run"]], env=env, cwd=tmp,
                                         text=True, capture_output=True, timeout=10)
                    self.assertEqual(run.returncode == 0, ok, run.stderr)


if __name__ == "__main__":
    unittest.main()
