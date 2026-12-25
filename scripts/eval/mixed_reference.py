"""Replay open and matched public partitions against native points and chord faces."""

import argparse
import json
import math
import subprocess
from collections import Counter, defaultdict
from pathlib import Path

import shapely as geo
from area_sweep import content_hash
from mixed_blocks import evaluate
from mixed_faces import compare_faces
from mixed_intervals import directed, native_point
from mixed_replay import cells


def native_hits(out):
    data = out["geometry"]
    sources = out["sources"]
    if len(data["hits"]) != out["contact_records"]:
        raise ValueError("missing contact records")
    for h in data["hits"]:
        i, j = h["rows"]
        if i == j or not all(type(k) is int and 0 <= k < len(sources) for k in (i, j)):
            raise ValueError("invalid hit")
        a, b = (
            native_point(sources[k], t)
            for k, t in zip((i, j), h["parameters"], strict=True)
        )
        target = tuple(map(sum, zip(h["point"], data["offset"], strict=True)))
        distances = [math.dist((p.x, p.y), target) for p in (a, b)]
        distances.append(math.dist((a.x, a.y), (b.x, b.y)))
        gap = abs(a.z - b.z)
        if not all(map(math.isfinite, [*distances, gap])):
            raise ValueError("nonfinite native point")
        yield dict(rows=[sources[i]["row"], sources[j]["row"]],
                   xy=max(distances), z=gap, parameters=h["parameters"])


def verify(old, out, engine):
    for key in ("status", "reason", "current", "candidate", "current_input",
                "current_processed", "contact_records"):
        if old[key] != out[key]:
            raise ValueError("changed comparison", key)
    data = out["geometry"]
    for a, b, e in zip(old["sources"], out["sources"], data["entities"], strict=True):
        if a["row"] != b["row"] or any(
            a[k] != b[k] or a[k] != e[k] for k in ("handle", "document", "path", "type")
        ):
            raise ValueError("changed source")
    sides = directed(out)
    hits = list(native_hits(out))
    tol = data["tol"]
    if not math.isfinite(tol) or tol <= 0:
        raise ValueError("invalid tolerance")
    report = dict(index=old["index"], status=old["status"], sources=old["sources"],
                  tol=tol, hits=hits, faces=len(data["faces"]),
                  contributors={k: sum(map(len, v)) for k, v in sides.items()},
                  xy_outside=sum(h["xy"] > tol for h in hits),
                  z_outside=sum(h["z"] > tol for h in hits))
    edges = [e["points"] for e in data["edges"]]
    report["noded_shells"] = cells(edges)
    try:
        report["polygonizer_faces"] = compare_faces(data, engine)
    except ValueError as exc:
        report["review"] = str(exc)
    return report


def check_ring_intervals(binary, files, baseline, output):
    """Measure native-to-chord displacement, keeping non-native fit bases visible."""
    groups = defaultdict(list)
    seen = set()
    with baseline.open() as src:
        for r in map(json.loads, src):
            sha, index, g = r["sha256"], r["index"], r["graph"]
            if (sha, index) in seen:
                raise ValueError("duplicate partition")
            seen.add((sha, index))
            records = g["hole_intervals"]
            check = g["holes"]["joined"]["directed"]
            if (any(type(e["count"]) is not int or e["count"] < 1 for e in records)
                    or sum(e["count"] for e in records) != check["contributions"]
                    or check["unknown"] or check["split_unknown"]):
                raise ValueError("missing hole intervals")
            if records:
                groups[sha].extend((index, e) for e in records)
    if not groups:
        raise ValueError("no intervals")
    with output.open("x") as dst:
        for sha, group in groups.items():
            def export(mode, requests, *, sha=sha):
                data = "".join(json.dumps(q, allow_nan=False) + "\n" for q in requests)
                result = subprocess.check_output([binary, files[sha], mode], input=data,
                                                 text=True, timeout=180)
                return map(json.loads, result.splitlines())

            ids = sorted({e["row"] for _, e in group})
            sources = dict(zip(ids, export("--sources", ids), strict=True))
            requests = [([e["row"], e["chord"]], e["interval"]) for _, e in group]
            for (index, e), req, got in zip(group, requests, export("--intervals", requests), strict=True):
                source = sources[e["row"]]
                if (source["row"] != e["row"]
                        or [source[k] for k in ("document", "path", "handle", "type")] != e["source"]
                        or (got["chord"], got["interval"]) != req or got["points"] != e["points"]):
                    raise ValueError("changed interval source", index, e["row"])
                lifted = got["lift"]
                row = dict(sha256=sha, index=index, **e, lift=lifted)
                if lifted is None or lifted["basis"] not in ("line", "angle", "knots"):
                    row["review"] = "unsupported_basis"
                elif lifted["parameters"][0] == lifted["parameters"][1]:
                    row["review"] = "collapsed_parameters"
                else:
                    chord = geo.LineString(e["points"])
                    row["xy"] = []
                    for fraction, t in zip(e["interval"], lifted["parameters"], strict=True):
                        point = native_point(source, t)
                        target = chord.interpolate(fraction, normalized=True)
                        row["xy"].append(math.dist((point.x, point.y), (target.x, target.y)))
                print(json.dumps(row, allow_nan=False), file=dst)
            if content_hash(files[sha]) != sha:
                raise ValueError("drawing changed during replay")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rings", action="store_true", help="replay --audit-rings hole intervals")
    parser.add_argument("binary", type=Path)
    parser.add_argument("engine", type=Path, nargs="?")
    for k in ("fixtures", "baseline", "output"):
        parser.add_argument(k, type=Path)
    args = parser.parse_args()
    files = {content_hash(f): f for f in args.fixtures.rglob("*.dwg")}
    if args.rings:
        return check_ring_intervals(args.binary, files, args.baseline, args.output)
    if not args.engine:
        parser.error("polygonizer engine required without --rings")
    totals = Counter()
    with args.baseline.open() as src, args.output.open("x") as dst:
        for doc in map(json.loads, src):
            rows = [r for r in doc["report"]["partitions"] if r["status"] in ("open", "matched")]
            if not rows:
                continue
            if any(len(r["sources"]) != r["entity_count"] for r in rows):
                raise ValueError("truncated sources")
            jobs = [[s["row"] for s in r["sources"]] for r in rows]
            results = evaluate(args.binary, files[doc["sha256"]], jobs)
            for row, out in zip(rows, results, strict=True):
                report = verify(row, out, args.engine)
                report["sha256"] = doc["sha256"]
                print(json.dumps(report, allow_nan=False), file=dst, flush=True)
                totals[report.get("review", row["status"])] += 1
    print(dict(totals))


if __name__ == "__main__":
    main()
