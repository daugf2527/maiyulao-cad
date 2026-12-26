"""Replay one switch at a time on frozen face-count disagreements. Offline only."""

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import subprocess
import tempfile

from PIL import Image, ImageDraw
from area_sweep import content_hash
from mixed_intervals import compare
from mixed_replay import contacts

# The last pair checks the optional gap pass independently of area filtering.
STAGES = {
    "roundoff": "split,cluster,area",
    "split": "cluster,area",
    "cluster": "area",
    "repair": "area,gap",
    "filter": "gap",
    "default": "",
}


def read_trace(lines):
    current = None
    for event in map(json.loads, lines):
        tag, fields = event["node"], event["data"]
        if tag == "partition.begin":
            if current is not None:
                raise ValueError("nested partition")
            current = dict(**fields, graphs=[], faces=[], dropped=[])
        elif current is not None:
            if tag == "review.nodes":
                current["graphs"].append(fields)
            elif tag == "review.faces":
                current["faces"].append(fields["walks"])
            elif tag == "review.small_face":
                current["dropped"].append(fields)
            elif tag == "partition.end":
                graphs = current["graphs"]
                if (not graphs or sum(len(g["input"]) for g in graphs) != fields["input"]
                        or any(len(g["vertex"]) != 2 * len(g["split"]) for g in graphs)):
                    raise ValueError("missing split evidence")
                yield dict(current, **fields)
                current = None
    if current is not None:
        raise ValueError("incomplete partition")


def trial(probe, drawing, groups, switches):
    with tempfile.TemporaryDirectory() as tmp:
        log = Path(tmp) / "trace.jsonl"
        manifest = Path(tmp) / "rows.json"
        manifest.write_text(json.dumps(groups))
        env = dict(os.environ, CAD_REVIEW_FILE=str(drawing), CAD_REVIEW_GROUPS=str(manifest),
                   CAD_REVIEW_LINES=switches, CADPEEK_TRACE_JSONL=str(log), RAYON_NUM_THREADS="1")
        subprocess.run([probe, "--ignored", "--exact", "scene_ir::layer_probe::trace_partitions"],
                       env=env, timeout=120, check=True, stdout=subprocess.DEVNULL)
        with log.open() as f:
            return list(read_trace(f))


def signatures(walks):
    return Counter(json.dumps([w["points"], w["edges"]], sort_keys=True) for w in walks)


def check(old, detail, stages):
    row = detail["outcome"]
    review = compare(old, detail, locations=True)
    if tuple(stages) != tuple(STAGES):
        raise ValueError("incomplete policy sequence")
    if review["category"] != "face_count" or row["removed"] or row["current_truncated"]:
        raise ValueError("unsupported input")
    for name, stage in stages.items():
        if stage["rows"] != detail["rows"] or stage["input"] != row["current_input"]:
            raise ValueError("changed partition", name)
        for s, t in zip(row["sources"], stage["sources"], strict=True):
            if (s["document"], s["path"], s["handle"], s["type"]) != (
                t["source_document_id"], t["insert_handle_path"], t["handle_hex"], t["etype"]
            ):
                raise ValueError("changed identity", name)
        if [g["input"] for g in stage["graphs"]] != [g["input"] for g in stages["default"]["graphs"]]:
            raise ValueError("changed sampled input", name)
    if signatures(row["walks"]) != signatures(stages["default"]["walks"]):
        raise ValueError("changed default boundaries", old["index"])
    counts = {name: len(s["walks"]) for name, s in stages.items()}
    transitions = [b for a, b in zip(STAGES, list(STAGES)[1:]) if counts[a] != counts[b]]
    return dict(index=old["index"], counts=counts, changes=transitions,
                candidate=len(row["candidate"]), joins=review["endpoint_joins"],
                missed=review["separated_samples"], counterfactual=contacts(row))


def draw(path, row, summary):
    geom = row["geometry"]
    dx, dy = geom["offset"]
    lines = [s["points"] for s in row["sources"]]
    xs, ys = zip(*(p for line in lines for p in line))
    width, height = max(xs) - min(xs), max(ys) - min(ys)
    if min(width, height) <= 0:
        raise ValueError("degenerate face extent")
    scale = min(424 / width, 336 / height)
    center = (min(xs) + max(xs)) / 2, (min(ys) + max(ys)) / 2
    image = Image.new("RGB", (960, 440), "white")
    canvas = ImageDraw.Draw(image)
    for side, faces in enumerate((row["walks"], geom["faces"])):
        left = 480 * side
        def pixel(p, *, left=left):
            return (left + 240 + (p[0] - center[0]) * scale, 220 - (p[1] - center[1]) * scale)
        canvas.text((left + 22, 13), f"#{summary['index']}   {('Sampled', 'Native splits')[side]}   {len(faces)} faces",
                    fill="#1e354f", font_size=18)
        for line in lines:
            canvas.line(list(map(pixel, line)), fill="#adb8ca", width=2)
        for n, face in enumerate(faces):
            if side:
                ring = []
                for _, k, reverse in face["directed"]:
                    x, y = geom["edges"][k - 1]["points"][int(reverse)]
                    ring.append([x + dx, y + dy])
            else:
                ring = face["points"]
            canvas.line(list(map(pixel, ring + ring[:1])), fill=("#007973", "#9751b8", "#116ac5", "#bb6f00")[n % 4], width=3)
        for item in summary["joins"] + summary["missed"]:
            if "parameters" in item:
                hit, = [h for h in geom["hits"] if h["parameters"] == item["parameters"]
                        and [row["sources"][i]["row"] for i in h["rows"]] == item["rows"]]
                point = [hit["point"][0] + dx, hit["point"][1] + dy]
            else:
                point = item["point"]
            x, y = pixel(point)
            canvas.ellipse((x-6, y-6, x+6, y+6), outline="#d32631", width=2)
    canvas.text((22, 404), "   ".join(f"{k} {v}" for k, v in summary["counts"].items()),
                fill="#1e354f", font_size=16)
    image.save(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("baseline", "details", "fixtures", "probe", "output"):
        parser.add_argument(key, type=Path)
    args = parser.parse_args()
    files = {content_hash(f): f for f in args.fixtures.rglob("*.dwg")}
    args.output.mkdir(parents=True, exist_ok=False)
    binary = content_hash(args.probe)
    results = []
    with args.baseline.open() as src:
        for doc in map(json.loads, src):
            digest = doc["sha256"]
            rows = [r for r in doc["report"]["partitions"] if r["status"] == "face_count"]
            if not rows:
                continue
            with (args.details / (digest[:8] + ".detail")).open() as f:
                details = [r for r in map(json.loads, f) if r["outcome"]["status"] == "face_count"]
            groups = [r["rows"] for r in details]
            runs = [trial(args.probe, files[digest], groups, flags) for flags in STAGES.values()]
            if content_hash(files[digest]) != digest or content_hash(args.probe) != binary:
                raise ValueError("input changed")
            for old, detail, *samples in zip(rows, details, *runs, strict=True):
                stages = dict(zip(STAGES, samples, strict=True))
                report = check(old, detail, stages)
                report.update(sha256=digest, probe=binary)
                prefix = args.output / f"{digest[:8]}-{old['index']}"
                print(prefix.name, report["counts"], report["candidate"], len(report["joins"]),
                      len(report["missed"]), stages["repair"]["snapped"], flush=True)
                draw(prefix.with_suffix(".png"), detail["outcome"], report)
                prefix.with_suffix(".json").write_text(json.dumps(
                    dict(report=report, stages=stages, original=detail), allow_nan=False))
                results.append(report)
    if not results:
        raise ValueError("no face count cases")
    (args.output / "summary.json").write_text(json.dumps(results, allow_nan=False, indent=2))


if __name__ == "__main__":
    main()
