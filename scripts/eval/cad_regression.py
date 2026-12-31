"""Batch Model DWG regression, with isolated PDF controls and optional DWG reduction."""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import tempfile
from collections import Counter
from contextlib import contextmanager
from pathlib import Path
from types import SimpleNamespace

import cad_repro as repro
import pdf_entity_audit as audit
from cad_compare import compare, load_run

TRACE = "MAIYULAO_TRACE_JSONL"
# Production keeps a per-stage cap on trace.entity (#751). An exact reconciliation (#702)
# needs every event, so each traced run asks for a full record. trace.end still states the
# events each stage dropped and any drop makes the check incomplete (#877).
TRACE_ENTITY_LIMIT = "MAIYULAO_TRACE_ENTITY_LIMIT"
SITES = {
    "edit": "drawing/transaction.rs::edit_typed",
    "measure": "measure_search.rs::measure_only_typed",
    "render": "pdf_export.rs::export_pdf",
    "import": "pdf_ingest.rs::load_single_pdf_page_for_export_with_mode",
    "index": "origin_index.rs::build",
}


class IncompleteTrace(ValueError):
    """The journal counted trace.entity events it did not write: no exact verdict exists."""

    def __init__(self, suppressed):
        self.suppressed = dict(sorted(suppressed.items()))
        detail = ", ".join(f"{stage}={count}" for stage, count in self.suppressed.items())
        super().__init__(f"Incomplete trace, unrecorded trace.entity events: {detail}")


def traced(trace):
    """Environment of one fully recorded CLI call."""
    return {**os.environ, TRACE: str(trace), TRACE_ENTITY_LIMIT: "full"}


def save(path, obj):
    tmp = path.with_suffix(".tmp")
    with tmp.open("w", encoding="utf-8") as stream:
        json.dump(obj, stream, ensure_ascii=False, allow_nan=False, sort_keys=True)
    tmp.replace(path)


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


@contextmanager
def stage(record, name):
    try:
        yield
    except repro.ERRORS as exc:
        if isinstance(exc, audit.TruncatedImport):
            name = "import"
        site = name
        if isinstance(exc, audit.CliFailure):
            if exc.verb in ("render", "measure"):
                site = exc.verb
            elif exc.verb == "query":
                site = "index"
        record["errors"][name] = {
            "type": type(exc).__name__,
            "detail": str(exc)[:600],
            "inspect": SITES.get(site),
        }
        if isinstance(exc, IncompleteTrace):
            record["errors"][name]["suppressed"] = exc.suppressed


def measure(binary, source, trace):
    result = audit.cli(
        binary,
        "measure",
        source,
        "--layout",
        "Model",
        "--only",
        "lengths",
        env=traced(trace),
    )
    return {
        "total": result["total_linear_length"],
        "units": result["units"]["insunits_code"],
        "basis": result["length_basis"],
        "degraded": result["degraded"],
        "reasons": result["degraded_reasons"],
        "truncated": result["depth_truncated_count"],
        "skipped": result["invalid_entities_skipped"],
    }


def edited_line(binary, source, trace):
    # An isolated source selection is independent of the drawing's plot extents.
    result = audit.evaluate(
        binary,
        source.parent,
        'cad.open("input.dwg",{layout:"Model"}).beginEdit().line(0,0,3,4).commit("edit.dwg")',
        env=traced(trace),
    )
    if not repro.strict_edit(result) or result["entities_created"] != 1:
        raise ValueError("Commit did not verify the new entity")
    with trace.open(encoding="utf-8") as stream:
        (uid,) = (
            e["data"]["source"]
            for e in map(json.loads, stream)
            if e["node"] == "trace.entity"
            and e["data"]["stage"] == "edit.output"
            and e["data"]["detail"]["published"]
        )
    edit = source.with_name("edit.dwg")
    args = (edit, "--layout", "Model", "--source", uid)
    env = traced(trace)
    length = audit.cli(binary, "measure", *args, env=env)
    image = source.with_name("line.png")
    render = audit.cli(binary, "render", *args, "-o", image, env=env)
    if (
        length["length_xy"] != 5
        or not image.stat().st_size
        or any(
            reply["entity"]["lineage_id"] != uid
            or reply["snapshot_version"] != result["snapshot_version"]
            for reply in (length, render)
        )
    ):
        raise ValueError("Edited line identity, length or render mismatch")
    replay = audit.cli(binary, "doctor", "--replay", trace, "--source", uid)
    events = replay["events"]
    if replay["entity_events_suppressed"]:
        raise IncompleteTrace(replay["entity_events_suppressed_by_stage"])
    if (
        not replay["complete"]
        or replay["truncated"]
        or not all(e["outcome"] for e in events)
        or not {"edit.output", "measure.source", "render.source"}.issubset(
            e["data"]["stage"] for e in events
        )
    ):
        raise ValueError("Incomplete edit trace")
    return {
        "source": uid,
        "length": length["length_xy"],
        "events": [e["data"]["stage"] for e in events],
    }


def summarize(report):
    parts, geometry = {}, {}
    for row in report["entities"]:
        uid = row["id"]
        for p in row["parts"]:
            mark = p["pdf"]
            if not mark or not mark["paint"]:
                continue
            key = f"{uid}/{mark['kind']}/{p['part']}"
            if key in parts:
                raise ValueError("Duplicate identity")
            parts[key] = [
                mark["paint"],
                len(p["outputs"]),
                p["indexed_paint_match"] and all(o["lineage_id"] for o in p["outputs"]),
            ]
        metrics = {
            k: [v["source"], v["returned"]]
            for k, v in row["geometry"].items()
            if isinstance(v, dict) and "delta" in v
        }
        if metrics:
            geometry[uid] = metrics
    return {"parts": parts, "geometry": geometry}


def findings(report, cases):
    """Keep omissions inspectable. Only matching, isolated controls establish a cause."""
    confirmed = {tuple(c["key"]): c for c in cases if c["confirmed"]}
    for row in report["entities"]:
        for p in row["parts"]:
            if "paint_not_imported" not in p["issues"]:
                continue
            key = (row["id"], p["pdf"]["kind"], p["part"])
            evidence = confirmed.get(key)
            yield {
                "key": key,
                "handle": row["handle"],
                "placements": row.get("source_path", {}).get("placements", []),
                "stage": "pdf_to_dwg",
                "verified": bool(evidence),
                "signal": evidence["signal"] if evidence else "paint_not_imported",
                "inspect": evidence["function"] if evidence else SITES["import"],
            }


def reconcile(events, data, measure_result):
    """Offset recorded entity events against every PDF mark and returned object.

    Only a complete journal can be offset exactly. A capped stage makes the counts
    differ without a missing entity, and a genuine loss can hide behind the cap, so
    any drop raises IncompleteTrace before the comparison instead of a verdict.
    """
    marks, imports, reasons, suppressed = Counter(), Counter(), Counter(), Counter()
    for event in events:
        d = event["data"]
        if event["node"] == "trace.end":
            if not d["ok"]:
                raise ValueError("Failed trace request")
            if "trace_entity_suppressed_by_stage" not in d:
                raise ValueError("Trace does not state dropped trace.entity events")
            suppressed.update(d["trace_entity_suppressed_by_stage"])
            continue
        if event["node"] != "trace.entity":
            continue
        t = d["detail"]
        if d["stage"] == "pdf.mark":
            marks[d["source"], t["part"], t["kind"]] += 1
        elif d["stage"] == "pdf.import":
            imports[d["source"], t["part"], t["kind"], t["handle"], t["lineage_id"]] += 1
        elif d["stage"] == "measure.contribution":
            reasons[t["reason"]] += 1
    if suppressed := +suppressed:
        raise IncompleteTrace(suppressed)
    totals = {
        "marks": marks.total(),
        "imports": imports.total(),
        "contributions": reasons.total(),
    }
    for row in data["entities"]:
        for part in row["parts"]:
            key = (row["id"], part["part"])
            if mark := part["pdf"]:
                marks[(*key, mark["kind"])] -= mark["spans"]
            for obj in part["outputs"]:
                imports[(*key, obj["origin_kind"], obj["handle"], obj["lineage_id"])] -= 1
    if marks != Counter() or imports != Counter():
        raise ValueError("Trace/PDF/returned identity mismatch")
    if measure_result and reasons != Counter(
        {k: v["count"] for k, v in measure_result["basis"]["by_reason"].items()}
    ):
        raise ValueError("Contribution trace mismatch")
    return totals


def verify_trace(binary, trace, data, measure_result):
    replay = audit.cli(binary, "doctor", "--replay", trace, "--limit", "1")
    if not replay["complete"]:
        raise ValueError("Unfinished trace")
    with trace.open(encoding="utf-8") as stream:
        return reconcile(map(json.loads, stream), data, measure_result)


def check_audit(report, record):
    idx = report["origin_index"]
    counts = report["summary"]
    record.update(
        summary=counts,
        conversion=report["import"],
        warnings=report["plot_warnings"],
        unsupported=idx["unsupported_count"],
        fonts=report["queries"][0].get("missing_shx_fonts"),
    )
    if (
        idx["depth_truncated_count"]
        or idx["cycle_refs_count"]
        or any(
            q.get(k)
            for q in report["queries"]
            for k in (
                "degraded",
                "missing_xref_blocks",
                "depth_truncated_count",
                "invalid_entities_skipped",
            )
        )
    ):
        raise ValueError(
            "Degraded drawing, unresolved external references or incomplete index"
        )
    if (
        counts["unresolved_instance"]
        or counts["ambiguous_instance"]
        or counts["origin_kind_mismatch"]
        or counts["part_out_of_range"]
    ):
        raise ValueError("Unresolved or ambiguous identity")


def replay_previous(binary, source, base, previous):
    results = {}
    for case in previous.get("cases", []):
        if not case["confirmed"]:
            continue
        code = case["signal"]
        if code not in repro.CODES.values():
            raise ValueError("Unknown baseline signal")
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            for variant in ("original", "solid"):
                file = variant + ".pdf"
                shutil.copyfile(base / code / file, folder / file)
                if digest(folder / file) != case["hashes"][variant]:
                    raise ValueError("Modified baseline reproducer")
            results[code] = repro.verify(
                binary, source, folder, case["scale"], tuple(case["key"])
            )
    return results


def sample(args, source, folder, previous):
    binary = args.binary
    record = {"errors": {}, "cases": []}
    with source.open("rb") as stream:
        version = stream.read(6).decode("ascii")
    record["format"] = version
    if version not in {"AC1032", "AC1021", "AC1024", "AC1027"}:
        raise ValueError("Expected a modern DWG")
    trace = folder / "model.jsonl"
    with stage(record, "measure"):
        m = record["measure"] = measure(binary, source, trace)
        if m["degraded"] or m["truncated"] or m["skipped"]:
            raise ValueError(
                f"Partial length coverage: {m['reasons']}, truncated={m['truncated']}, skipped={m['skipped']}"
            )
    with stage(record, "edit"):
        record["edit"] = edited_line(binary, source, folder / "edit.jsonl")
    if previous:
        with stage(record, "replay"):
            record["replay"] = replay_previous(
                binary, source, args.baseline / folder.name, previous
            )
    with stage(record, "audit"):
        data = audit.analyze(
            SimpleNamespace(
                binary=binary,
                source=source,
                out=source.parent / "audit",
                pdf=None,
                copy=None,
                require_index=True,
            ),
            env=traced(trace),
        )
        check_audit(data, record)
        save(folder / "parts.json", summarize(data))
    if "audit" in record["errors"] or "import" in record["errors"]:
        return record
    with stage(record, "trace"):
        record["trace"] = verify_trace(binary, trace, data, record.get("measure"))
    with stage(record, "repro"):
        record["cases"] = repro.reproduce(binary, source, data, folder)
        for case in record["cases"]:
            dest = folder / case["signal"]
            case["hashes"] = {
                v: digest(dest / (v + ".pdf")) for v in ("original", "solid")
            }
    save(folder / "findings.json", list(findings(data, record["cases"])))
    with stage(record, "native"):
        for case in record["cases"]:
            dest = folder / case["signal"]
            if (
                args.dwg_attempts
                and case["confirmed"]
                and "edit" not in record["errors"]
            ):
                case["native"] = repro.reduce_dwg(
                    binary, source, case, dest / "reduced.dwg", args.dwg_attempts
                )
    return record


def run(args):
    args.binary = args.binary.resolve(strict=True)
    previous = load_run(args.baseline) if args.baseline else {}
    run_data = {
        "schema": 1,
        "binary_sha256": digest(args.binary),
        "files": {},
        "version": subprocess.check_output(
            [args.binary, "--version"], text=True, timeout=300
        ).strip(),
        "complete": False,
    }
    files = run_data["files"]
    args.out.mkdir(parents=True, exist_ok=False, mode=0o700)
    save(args.out / "run.json", run_data)
    for path in args.sources:
        with tempfile.TemporaryDirectory() as wd:
            src = Path(wd) / "input.dwg"
            shutil.copyfile(path, src)
            key = digest(src)
            if key in files:
                continue
            dest = args.out / key
            dest.mkdir()
            rec = {"errors": {}}
            with stage(rec, "input"):
                rec = sample(args, src, dest, previous.get(key))
            files[key] = rec
            save(args.out / "run.json", run_data)
            print(
                key[:12],
                rec.get("format"),
                "missing",
                rec.get("summary", {}).get("unimported_painted_parts"),
                "confirmed",
                sum(c["confirmed"] for c in rec.get("cases", [])),
                "errors",
                list(rec["errors"]),
                flush=True,
            )
    run_data["complete"] = True
    save(args.out / "run.json", run_data)
    incomplete = any(r["errors"] for r in files.values())
    failed = args.fail_on_loss and any(
        r.get("summary", {}).get("unimported_painted_parts") for r in files.values()
    )
    if args.baseline:
        changes = compare(previous, files, args.baseline, args.out)
        save(args.out / "diff.json", changes)
        incomplete |= any(v["incomplete"] for v in changes.values())
        failed |= any(v.get("review") for v in changes.values())
    return 2 if incomplete else int(failed)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("sources", nargs="+", type=Path)
    parser.add_argument("--bin", dest="binary", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument(
        "--baseline",
        type=Path,
        help="Previous run directory, including its PDF controls",
    )
    parser.add_argument("--fail-on-loss", action="store_true")
    parser.add_argument(
        "--dwg-attempts",
        type=int,
        default=0,
        help="Strict DWG reduction trials per confirmed example",
    )
    args = parser.parse_args()
    if args.dwg_attempts < 0:
        parser.error("Negative trial budget")
    os.environ.pop(TRACE, None)
    os.environ.pop(TRACE_ENTITY_LIMIT, None)
    try:
        return run(args)
    except repro.ERRORS as exc:
        parser.exit(2, f"{type(exc).__name__}: {exc}\n")


if __name__ == "__main__":
    raise SystemExit(main())
