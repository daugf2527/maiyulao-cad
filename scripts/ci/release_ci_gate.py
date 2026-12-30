#!/usr/bin/env python3
"""Resolve a release tag and require successful CI on that exact main push.

The control script belongs to the workflow revision, not the (possibly
historical) tag being published. Resolve once for all builds, then check again
before publication. All operations are read-only on the remote.
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import subprocess
import sys

# Keep the release tag grammar in sync with sync_versions.SEMVER_RE.
TAG = re.compile(r"v[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.-]+)?")
SHA = re.compile(r"[0-9a-f]{40}")
REPO = re.compile(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+")
CI_PATH = ".github/workflows/ci.yml"
STATUSES = {"completed", "in_progress", "queued", "requested", "waiting", "pending"}
CONCLUSIONS = {
    "action_required", "cancelled", "failure", "neutral", "skipped",
    "stale", "success", "timed_out", "startup_failure",
}


class GateError(ValueError):
    """Release source or CI evidence cannot be verified."""


@dataclass(frozen=True)
class Run:
    id: int
    number: int
    attempt: int
    status: str
    conclusion: str | None


def command_output(args: list[str], label: str) -> str:
    try:
        return subprocess.run(
            args, check=True, capture_output=True, text=True, timeout=120,
        ).stdout
    except subprocess.CalledProcessError as exc:
        # Do not log CLI stderr (it can include authenticated remote URLs).
        raise GateError(f"{label} failed (exit {exc.returncode})") from exc
    except (OSError, subprocess.TimeoutExpired, UnicodeError) as exc:
        raise GateError(f"{label} unavailable or timed out") from exc


def resolve_tag(tag: str, push_sha: str | None = None) -> str:
    if not TAG.fullmatch(tag):
        raise GateError("Expected an existing release tag vX.Y.Z (optionally prerelease/build metadata)")
    # Never interpret an input as a branch, arbitrary revision or abbreviated SHA.
    # Fetch into FETCH_HEAD, then explicitly peel annotated tags to a commit.
    command_output(
        ["git", "fetch", "--no-tags", "--depth=1", "origin", f"refs/tags/{tag}"],
        f"Fetch release tag {tag}",
    )
    sha = command_output(
        ["git", "rev-parse", "--verify", "FETCH_HEAD^{commit}"],
        f"Resolve release tag {tag} to a commit",
    ).strip()
    if not SHA.fullmatch(sha):
        raise GateError("Expected a full tag commit SHA")
    if push_sha is not None:
        if not SHA.fullmatch(push_sha):
            raise GateError("Expected the full tag-push SHA")
        pushed = command_output(
            ["git", "rev-parse", "--verify", f"{push_sha}^{{commit}}"],
            f"Peel tag-push SHA {push_sha} (current {tag} at {sha})",
        ).strip()
        if pushed != sha:
            raise GateError(f"Tag {tag} now points to {sha}, not the pushed commit {pushed}")
    return sha


def positive_int(value: object, field: str) -> int:
    if type(value) is not int or value < 1:
        raise GateError(f"Malformed workflow run {field}")
    return value


def is_main_ci_path(path: object, repo: str) -> bool:
    # The REST schema documents an owner/repo-qualified path and examples
    # with @main, while live responses can contain just the relative path.
    # Accept only this workflow on main, with an optional same-repo prefix.
    if not isinstance(path, str):
        return False
    prefix = f"{repo}/"
    if path[:len(prefix)].lower() == prefix.lower():
        path = path[len(prefix):]
    return path in (CI_PATH, f"{CI_PATH}@main", f"{CI_PATH}@refs/heads/main")


def validate_run(raw: object, repo: str, sha: str) -> Run:
    if not isinstance(raw, dict):
        raise GateError("Malformed workflow run")
    # The query already filters to main push runs of ci.yml. Verify the returned
    # provenance instead of accepting a success from a fork, PR or other workflow.
    for key in ("repository", "head_repository"):
        metadata = raw.get(key)
        name = metadata.get("full_name") if isinstance(metadata, dict) else None
        if not isinstance(name, str) or name.lower() != repo.lower():
            raise GateError(f"Unexpected workflow run {key}")
    if (
        not is_main_ci_path(raw.get("path"), repo)
        or raw.get("event") != "push"
        or raw.get("head_branch") != "main"
        or raw.get("head_sha") != sha
    ):
        raise GateError("Unexpected CI workflow, event, branch or commit SHA")
    status, conclusion = raw.get("status"), raw.get("conclusion")
    if not isinstance(status, str) or status not in STATUSES:
        raise GateError("Unrecognized workflow run status")
    if "conclusion" not in raw or (
        conclusion is not None
        and (not isinstance(conclusion, str) or conclusion not in CONCLUSIONS)
    ):
        raise GateError("Unrecognized workflow run conclusion")
    return Run(
        positive_int(raw.get("id"), "id"),
        positive_int(raw.get("run_number"), "run_number"),
        positive_int(raw.get("run_attempt"), "run_attempt"),
        status, conclusion,
    )


def ordered_runs(pages: object, repo: str, sha: str) -> list[Run]:
    """Validate all gh api --paginate response pages, newest logical run last."""
    if not isinstance(pages, list) or not pages:
        raise GateError("Missing workflow run response pages")
    total = None
    by_number: dict[int, Run] = {}
    ids: set[int] = set()
    for page in pages:
        if not isinstance(page, dict):
            raise GateError("Malformed workflow run response page")
        count, records = page.get("total_count"), page.get("workflow_runs")
        if type(count) is not int or count < 0 or not isinstance(records, list):
            raise GateError("Malformed workflow run response")
        if total is not None and total != count:
            raise GateError("Workflow run count changed during pagination")
        total = count
        for raw in records:
            run = validate_run(raw, repo, sha)
            if run.id in ids or run.number in by_number:
                raise GateError("Duplicate workflow runs; cannot establish the latest run reliably")
            ids.add(run.id)
            by_number[run.number] = run
    if len(ids) != total:
        raise GateError("Incomplete workflow run response; retry CI lookup")
    # run_number increases for each new logical run, whereas a rerun retains its
    # run_number/id and increments run_attempt (the list endpoint returns the
    # current attempt). A rerun of an older logical run must not hide a newer one.
    return [by_number[number] for number in sorted(by_number)]


def decode_pages(output: str) -> list[object]:
    # gh api --paginate emits a sequence of JSON values (possibly juxtaposed
    # without whitespace). Decode each complete page, including on older gh
    # versions that do not support --slurp.
    decoder = json.JSONDecoder()
    pages: list[object] = []
    pos = 0
    try:
        while pos < len(output):
            while pos < len(output) and output[pos].isspace():
                pos += 1
            if pos < len(output):
                page, pos = decoder.raw_decode(output, pos)
                pages.append(page)
    except json.JSONDecodeError as exc:
        raise GateError("Invalid JSON from main CI lookup") from exc
    return pages


def validate_target(repo: str, sha: str) -> None:
    if not REPO.fullmatch(repo) or any(part in (".", "..") for part in repo.split("/")):
        raise GateError("Expected GitHub repository owner/name")
    if not SHA.fullmatch(sha):
        raise GateError("Expected a full 40-character commit SHA")


def check_main_ci(repo: str, sha: str) -> None:
    validate_target(repo, sha)
    print(f"Checking main CI for {repo}@{sha}", flush=True)
    endpoint = (
        f"repos/{repo}/actions/workflows/ci.yml/runs"
        f"?branch=main&event=push&head_sha={sha}&per_page=100"
    )
    # Do not filter by conclusion/status: a prior success must not conceal a
    # newer pending/failed/cancelled run.
    output = command_output(
        ["gh", "api", "--method", "GET", "--paginate", endpoint],
        "Main CI lookup",
    )
    runs = ordered_runs(decode_pages(output), repo, sha)
    if not runs:
        raise GateError(f"No main push CI for {sha}")
    for run in runs:
        # Link the actual attempt, retaining the workflow's run history and the
        # attempt count so an earlier failure isn't silently replaced by success.
        print(
            f"Main CI #{run.number}, id={run.id}, attempt={run.attempt}, "
            f"{run.status}/{run.conclusion or 'none'}: "
            f"https://github.com/{repo}/actions/runs/{run.id}/attempts/{run.attempt}",
            flush=True,
        )
    latest = runs[-1]
    if (latest.status, latest.conclusion) != ("completed", "success"):
        raise GateError(
            f"Main CI for {sha} is {latest.status}/{latest.conclusion or 'none'}"
        )
    print(f"Main CI passed for {sha} (run {latest.id}, attempt {latest.attempt})")


def record_override(repo: str, tag: str, sha: str) -> None:
    reason = os.environ.get("CI_GATE_SKIP_REASON", "")
    if not reason.strip():
        raise GateError("skip_ci_gate requires a nonblank ci_gate_skip_reason")
    workflow_actor = os.environ.get("GITHUB_ACTOR")
    actor = os.environ.get("GITHUB_TRIGGERING_ACTOR") or workflow_actor
    run_id = os.environ.get("GITHUB_RUN_ID", "")
    attempt = os.environ.get("GITHUB_RUN_ATTEMPT", "")
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if (not actor or not workflow_actor or not summary
            or not all(re.fullmatch(r"[1-9][0-9]*", value) for value in (run_id, attempt))):
        raise GateError("Cannot audit skip_ci_gate without actor, run/attempt and Actions summary")
    # JSON quotes newlines/control characters; the indented Summary code block
    # keeps operator-provided text inert as Markdown as well as in the runner log.
    record = json.dumps({
        "decision": "skip_ci_gate", "tag": tag, "target_sha": sha, "reason": reason,
        "actor": actor, "workflow_actor": workflow_actor,
        "run": f"https://github.com/{repo}/actions/runs/{run_id}/attempts/{attempt}",
    }, ensure_ascii=False)
    # Preserve readable international reasons, but quote invisible characters
    # and both legacy/current runner command markers in the single log record.
    record = "".join(ch if ch.isprintable() else json.dumps(ch)[1:-1] for ch in record)
    record = record.replace("#", r"\u0023").replace("::", r"\u003a\u003a")
    try:
        with Path(summary).open("a", encoding="utf-8") as stream:
            stream.write(f"\n### Manual release CI override\n\n    {record}\n")
    except OSError as exc:
        raise GateError("Unable to write CI override to the Actions summary") from exc
    print(f"Manual release CI override: {record}", flush=True)


def verify_release(repo: str, tag: str, sha: str) -> None:
    validate_target(repo, sha)
    if repo.lower() != os.environ.get("GITHUB_REPOSITORY", "").lower():
        raise GateError("Release repository does not match the workflow repository")
    actual = resolve_tag(tag)
    if actual != sha:
        raise GateError(f"Tag {tag} moved from the staged commit {sha} to {actual}")
    event = os.environ.get("GITHUB_EVENT_NAME")
    if event not in ("push", "workflow_dispatch"):
        raise GateError("Expected a tag push or workflow_dispatch")
    skip = os.environ.get("CI_GATE_SKIP", "false")
    if skip == "false":
        check_main_ci(repo, sha)
    elif skip == "true" and event == "workflow_dispatch":
        record_override(repo, tag, sha)
    else:
        raise GateError("Only an explicit workflow_dispatch may skip the CI gate")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    resolve = commands.add_parser("resolve-tag", help="Print the existing remote tag's peeled commit")
    resolve.add_argument("--tag", required=True)
    resolve.add_argument("--push-sha", help="On tag push, verify the event and remote tag peel to the same commit")
    verify = commands.add_parser("verify-release", help="Recheck the staged tag, then apply the release CI policy")
    verify.add_argument("--repo", required=True)
    verify.add_argument("--sha", required=True)
    verify.add_argument("--tag", required=True)
    check = commands.add_parser("check", help="Require latest main push CI success for an exact commit")
    check.add_argument("--repo", required=True)
    check.add_argument("--sha", required=True)
    args = parser.parse_args()
    try:
        if args.command == "resolve-tag":
            print(resolve_tag(args.tag, args.push_sha))
        elif args.command == "verify-release":
            verify_release(args.repo, args.tag, args.sha)
        else:
            check_main_ci(args.repo, args.sha)
    except GateError as exc:
        target = getattr(args, "sha", None)
        hint = ""
        if target and SHA.fullmatch(target):
            hint = f" [target {target}] Check or rerun main push CI for this exact SHA, then retry release."
        print(f"Release CI gate: {exc}.{hint}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
