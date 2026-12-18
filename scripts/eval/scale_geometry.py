"""Check analytic totals, peak RSS and cross-worker determinism on synthetic DXFs."""
import argparse
import json
import math
import os
import subprocess
from pathlib import Path

import ezdxf
from saferun import safe_run

CASES = ("circle", "rectangle", "bulge", "hatch", "spline", "grid")


def fixture(path, name, n):
    doc = ezdxf.new("R2013", units=4)
    m = doc.modelspace()
    for i in range(n):
        x, y = 10 * (i % 256), 10 * (i // 256)
        box = [(x, y), (x+4, y), (x+4, y+3), (x, y+3)]
        if name == "circle":
            m.add_circle((x, y), 2)
        elif name == "rectangle":
            m.add_lwpolyline(box, close=True)
        elif name == "bulge":
            m.add_lwpolyline([(x, y, 1), (x+4, y, 0), (x+2, y+1, 0)], format="xyb", close=True)
        elif name == "hatch":
            m.add_hatch().paths.add_polyline_path(box, is_closed=True)
        elif name == "spline":
            m.add_open_spline([(x, y), (x+2, y+3), (x+4, y)], degree=2)
            m.add_line((x, y), (x+4, y))
        elif name == "grid":
            m.add_line((i, -1), (i, n))
            m.add_line((-1, i), (n, i))
    doc.saveas(path)
    # x=4t, y=6t(1-t); integrate y dx and hypot(4,6-12t) on [0,1].
    curve = math.sqrt(52)/2 + 4/3*math.asinh(1.5)
    count, length, area, hatch = {
        "circle": (n, 4*math.pi*n, 4*math.pi*n, 0),
        "rectangle": (n, 14*n, 12*n, 0),
        "bulge": (n, (2*math.pi+2*math.sqrt(5))*n, (2*math.pi+2)*n, 0),
        "hatch": (n, 0, 0, 12*n),
        "spline": (2*n, (curve+4)*n, 4*n, 0),
        "grid": (2*n, 2*n*(n+1), (n-1)**2, 0),
    }[name]
    return {"total_visible_entities": count, "total_linear_length": length,
            "total_net_area": area, "total_gross_area": area, "hatch_area": hatch}


def measure(binary, path, workers, timeout, expected):
    env = {**os.environ, "RAYON_NUM_THREADS": str(workers)}
    env.pop("CADPEEK_MEASURE_CACHE_DIR", None)
    run = safe_run([binary, "measure", path, "--layout", "Model", "--no-rotate", "--json"],
                   timeout=timeout, env=env)
    result = {"threads": workers, "seconds": run["sec"], "peak_mib": run["rss_mb"], "exit": run["rc"]}
    if run["rc"] or not run["rss_mb"]:
        return {**result, "status": "error", "detail": run["err"]}
    data = json.loads(run["out"])
    actual = {k: data.get(k) for k in expected}
    result.update(actual=actual, certainty=data.get("area_certainty"), reasons=data.get("degraded_reasons"))
    if (data.get("degraded") and data.get("loops_incomplete") and result["reasons"]
            and actual["total_net_area"] is None and result["certainty"] == "unavailable"):
        return {**result, "status": "partial"}
    complete = (data.get("ok") is True and data.get("degraded") is False
                and data.get("loops_incomplete") is False
                and data.get("invalid_entities_skipped") == data.get("depth_truncated_count") == 0)
    failures = []
    for key, value in expected.items():
        tol = 1e-7 if key == "total_linear_length" else 1e-9
        if type(actual[key]) not in (int, float) or not math.isclose(actual[key], value, rel_tol=tol):
            failures.append(key)
    if result["certainty"] not in ("exact", "approximate") or not complete:
        failures.append("completeness")
    return {**result, "status": "mismatch" if failures else "pass", "failed": failures}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("--cases", choices=CASES, nargs="+", default=CASES)
    parser.add_argument("--count", type=int, default=1000)
    parser.add_argument("--grid", type=int, default=64, help="lines per axis")
    parser.add_argument("--threads", type=int, nargs="+", default=[1, 4])
    parser.add_argument("--timeout", type=int, default=180)
    args = parser.parse_args()
    if min(args.count, args.timeout, *args.threads) < 1 or args.grid < 2:
        parser.error("positive counts, timeout and workers required; grid >= 2")
    binary = args.binary.resolve()
    build = json.loads(subprocess.check_output([binary, "--version", "--json"], timeout=10))["build_id"]
    args.out.mkdir(parents=True, exist_ok=False)
    statuses = set()
    with (args.out / "results.ndjson").open("x") as stream:
        for case in args.cases:
            n = args.grid if case == "grid" else args.count
            path = args.out / f"{case}.dxf"
            expected = fixture(path, case, n)
            reference = None
            for workers in args.threads:
                row = measure(binary, path, workers, args.timeout, expected)
                row.update(case=case, n=n, build=build, expected=expected,
                           budget_mb=os.getenv("CADPEEK_WORKING_SET_MB", "2048"))
                signature = (row["status"], row.get("actual"), row.get("certainty"))
                if reference is None:
                    reference = signature
                elif signature != reference:
                    row["status"] = "worker_mismatch"
                statuses.add(row["status"])
                print(json.dumps(row), file=stream, flush=True)
                print(case, workers, row["status"], row["seconds"], row["peak_mib"], flush=True)
    if statuses != {"pass"}:
        raise SystemExit(2 if statuses <= {"pass", "partial"} else 1)


if __name__ == "__main__":
    main()
