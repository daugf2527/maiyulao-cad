"""Independent verification jobs. Exit 0 passed, 1 failed, 2 incomplete."""
from __future__ import annotations

import argparse
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

import common

# Assign each test to one evidence category. Do not count legacy snapshots as truth.
SUITES = {
    "runtime": [
        "tests/test_loop_workspace.py",
        "tests/test_runtime_stress.py",
        "tests/test_mcp_transport.py",
        "tests/test_python_runtime.py",
        "tests/test_layer_contracts.py::test_hostile_processes",
    ],
    "contract": [
        "scripts/eval/source_loss_checks.py::test_lost_solid_is_reported",
        "tests/test_build_consistency.py",
        "tests/test_layer_contracts.py::test_three_interfaces",
        "tests/test_layer_contracts.py::test_source_identity_three_interfaces",
        "tests/test_geometry_contracts.py::test_dimension_source_distinguishes_override_from_geometry",
        "tests/test_geometry_and_pagination_phase4.py::test_text_pagination_snapshot_version_detects_mid_pagination_edits",
        "tests/test_review_hardening_regressions.py::test_p1_pagination_snapshot_covers_attached_xrefs_cli_and_mcp",
        "tests/test_writeback_fidelity.py::test_title_block_iso_xdata_1005_cli_mcp_pyo3_strict_contract",
    ],
    "consistency": [
        "tests/test_public_15_dwg_gate.py::test_public_dwgs_license_clean_and_manifest_complete",
        "tests/test_layer_contracts.py::test_conservation",
        "tests/test_layer_contracts.py::test_paper_length_conservation",
        "tests/test_public_15_dwg_gate.py::test_public_text_pages_match_inspect",
        "tests/test_review_hardening_regressions.py::test_p0_missing_xref_degrades_measure_loops_and_audit_consistently",
        "tests/test_p0_p1_runtime_audit_gate.py::test_g10_xref_insbase_aligns_across_query_and_render",
        "tests/test_architecture_governance.py::test_a4_layer_jobs_match_isolated_input_and_skip_unused_work",
    ],
    "independent": [
        "tests/test_geometry_contracts.py::test_presentation_source_diff_and_roundtrip",
        "tests/test_geometry_contracts.py::test_edit_keeps_extension_references_live",
        "tests/test_geometry_contracts.py::test_style_definition_and_inline_format_are_not_plain_text",
        "tests/test_spline_conservation.py",
        "tests/test_spline_branches.py",
        "tests/test_source_curve_metrics.py",
        "scripts/eval/source_loss_checks.py::test_world_projection",
        "scripts/eval/source_loss_checks.py::test_nested_planar_block",
        "scripts/eval/source_loss_checks.py::test_strict_reference_accounts_for_visibility_and_strokes",
        "scripts/eval/source_loss_checks.py::test_full_t5_requires_net_evidence",
        "tests/test_layer_contracts.py::test_upstream_dwg",
        "tests/test_layer_contracts.py::test_solid_projection",
        "tests/test_layer_contracts.py::test_solid_instances",
        "tests/test_layer_contracts.py::test_projection_overlap",
        "tests/test_layer_contracts.py::test_raw_geometry",
        "tests/test_layer_contracts.py::test_public_annotations",
        "tests/test_geometry_and_pagination_phase4.py::test_cross_layer_curved_holes_and_islands_analytic_parity",
        "tests/test_geometry_and_pagination_phase4.py::test_mirrored_scaled_insert_curved_jacobian_parity",
        "tests/test_geometry_and_pagination_phase4.py::test_non_rectangular_concave_l_shaped_viewport_clip_analytic",
    ],
}
FULL = "scripts/eval/real_reference_checks.py"


def read_results(xml, rc):
    cases = []
    root = ET.parse(xml)
    suites = list(root.iter("testsuite"))
    for test in root.iter("testcase"):
        issue = next((c for c in test if c.tag in ("error", "failure", "skipped")), None)
        status = "passed" if issue is None else ("incomplete" if issue.tag == "skipped" else "failed")
        case = {"id": test.get("classname", "") + "::" + test.attrib["name"], "status": status}
        if issue is not None:
            case["reason"] = issue.get("message", issue.tag)[:400]
        cases.append(case)
    if (not suites or sum(int(s.attrib["tests"]) for s in suites) != len(cases)
            or any(int(s.get("errors", 0)) or int(s.get("failures", 0)) for s in suites)):
        return {"status": "failed", "reason": "inconsistent or failing test report", "cases": cases}
    if rc != 0 or not cases or len({case["id"] for case in cases}) != len(cases) or any(
        c["status"] == "failed" for c in cases
    ):
        status = "failed"
    elif any(c["status"] == "incomplete" for c in cases):
        status = "incomplete"
    else:
        status = "passed"
    return {"status": status, "cases": cases}


def run_layer(name, selectors, directory, env, timeout):
    xml = directory / (name + ".xml")
    cmd = [sys.executable, "-m", "pytest", "-q", "--tb=short", "-rs", "--junitxml", str(xml), *selectors]
    started = time.monotonic()
    with (directory / (name + ".log")).open("x", encoding="utf-8") as log:
        child = subprocess.Popen(cmd, cwd=common.REPO, env=env, stdout=log,
                                 stderr=subprocess.STDOUT, start_new_session=True)
        try:
            rc = child.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            child.wait()
            return {"status": "failed", "reason": "timeout", "cases": [], "seconds": timeout}
    try:
        result = read_results(xml, rc)
    except (OSError, ET.ParseError, KeyError, ValueError) as exc:
        result = {"status": "failed", "reason": type(exc).__name__, "cases": []}
    result.update(exit_code=rc, seconds=round(time.monotonic() - started, 2))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--layer", choices=SUITES, action="append")
    parser.add_argument("--full", action="store_true", help="require independent public drawing references")
    parser.add_argument("--timeout", type=int, default=600, help="deadline in seconds per layer")
    parser.add_argument("--parallel", action="store_true", help="run selected layers concurrently")
    parser.add_argument("--jobs", type=int, help="maximum concurrent layer processes (default: selected layers)")
    parser.add_argument("--out", type=Path, default=common.OUT / "verification")
    args = parser.parse_args()
    selected = list(dict.fromkeys(args.layer or SUITES))
    if args.timeout < 1 or (args.jobs is not None and args.jobs < 1) or (args.full and "independent" not in selected):
        parser.error("positive timeout/jobs required, --full requires the independent layer")
    if not __debug__:
        parser.error("verification requires assertions")
    args.out.mkdir(parents=True, exist_ok=True)
    run = Path(tempfile.mkdtemp(prefix="run-", dir=args.out)).resolve()
    print(f"Reports in {run}", flush=True)
    binary = common.cad_bin()
    base_env = dict(os.environ, **{key: binary for key in common.CLI_KEYS})
    for key in ("PYTEST_ADDOPTS", "PYTEST_PLUGINS", "PYTHONOPTIMIZE"):
        base_env.pop(key, None)
    report = {"schema": 1, "full": args.full, "selected": selected, "layers": {}}
    try:
        build = json.loads(subprocess.check_output([binary, "--version", "--json"], timeout=15))
        if build.get("ok") is not True or not build.get("build_id"):
            raise ValueError("missing candidate build identity")
        report["build_id"] = build["build_id"]
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        report.update(status="failed", reason=type(exc).__name__)
        (run / "summary.json").write_text(json.dumps(report, indent=2))
        return 1
    def execute(name):
        selectors = list(SUITES[name])
        env = dict(base_env)
        if name == "independent":
            env["CAD_LENGTH_TRACE"] = str(run / "length_trace")
            if args.full:
                selectors.append(FULL)
        else:
            env.pop("CAD_LENGTH_TRACE", None)
        try:
            result = run_layer(name, selectors, run, env, args.timeout)
        except OSError as exc:
            result = {"status": "failed", "reason": type(exc).__name__, "cases": []}
        except Exception as exc:
            result = {"status": "failed", "reason": f"{type(exc).__name__}: {exc}", "cases": []}
        result["counts"] = {s: sum(c["status"] == s for c in result["cases"])
                            for s in ("passed", "failed", "incomplete")}
        return name, result

    if args.parallel and len(selected) > 1:
        workers = min(args.jobs or len(selected), len(selected))
        with ThreadPoolExecutor(max_workers=workers, thread_name_prefix="verify-layer") as pool:
            futures = [pool.submit(execute, name) for name in selected]
            completed = (future.result() for future in as_completed(futures))
            results = dict(completed)
    else:
        results = dict(execute(name) for name in selected)
    for name in selected:
        result = results[name]
        report["layers"][name] = result
        (run / (name + ".json")).write_text(json.dumps(result, indent=2))
        print(name, result["status"], result["counts"], flush=True)
    states = {r["status"] for r in report["layers"].values()}
    report["status"] = "failed" if "failed" in states else "incomplete" if "incomplete" in states else "passed"
    (run / "summary.json").write_text(json.dumps(report, indent=2))
    return {"passed": 0, "failed": 1, "incomplete": 2}[report["status"]]


if __name__ == "__main__":
    sys.exit(main())
