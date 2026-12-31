#!/usr/bin/env python3
"""Audit Model-space CAD -> layered PDF -> CAD by source identity, offline."""

import argparse
import json
import math
import re
import subprocess
import sys
from collections import Counter, defaultdict
from pathlib import Path

import pikepdf

TAG = "/MaiyulaoOriginV1"
PAINT = {
    "S",
    "s",
    "f",
    "F",
    "f*",
    "B",
    "B*",
    "b",
    "b*",
    "Do",
    "Tj",
    "TJ",
    "'",
    '"',
    "sh",
}
CURVES = {"LINE", "ARC", "CIRCLE", "ELLIPSE", "LWPOLYLINE", "POLYLINE", "SPLINE"}
PAGE_SIZE = 5000


class CliFailure(ValueError):
    def __init__(self, verb, reply):
        self.verb = verb
        self.code = reply.get("error_code", "CLI_ERROR")
        super().__init__(f"{self.code}: {reply.get('message', str(reply))[:1000]}")


def cli(binary, *args, env=None):
    proc = subprocess.run(
        [binary, *args, "--json"],
        capture_output=True,
        text=True,
        timeout=300,
        check=False,
        env=env,
    )
    try:
        reply = json.loads(proc.stdout)
    except json.JSONDecodeError as exc:
        raise ValueError((proc.stdout + proc.stderr)[-2000:]) from exc
    bare_index = (
        args[0] == "query" and "--origin-index" in args and "instances" in reply
    )
    if proc.returncode or not reply.get("ok", bare_index):
        raise CliFailure(args[0], reply)
    return reply.get("result", reply)


def evaluate(binary, folder, expression, *, env=None):
    return cli(
        binary, "eval", "--workspace", folder, "--code", "return " + expression, env=env
    )


def raw_entities(binary, source):
    obj = f'cad.open({json.dumps(source.name)},{{layout:"Model"}})'
    rows = {}
    while True:
        options = {
            "lineage": True,
            "include_hidden": True,
            "offset": len(rows),
            "limit": PAGE_SIZE,
        }
        page = evaluate(
            binary, source.parent, f"{obj}.rawEntities({json.dumps(options)})"
        )
        for row in page:
            if not row.get("lineage"):
                raise ValueError("CLI does not return rawEntities({lineage:true})")
            uid = row["lineage"]["id"]
            if uid in rows:
                raise ValueError(f"Duplicate native ID {uid}")
            rows[uid] = row
        if len(page) < PAGE_SIZE:
            return rows


def query(binary, path):
    rows = []
    snapshot = None
    while True:
        result = cli(
            binary,
            "query",
            path,
            "--layout",
            "Model",
            "--include-hidden",
            "--include-occluded",
            "--offset",
            str(len(rows)),
            "--limit",
            str(PAGE_SIZE),
        )
        if snapshot is not None and snapshot != result["snapshot_version"]:
            raise ValueError("Snapshot changed while paging")
        snapshot = result["snapshot_version"]
        rows.extend(result["entities"])
        if not result["truncated"]:
            if len(rows) != result["total"]:
                raise ValueError("Incomplete CAD query")
            return result, rows
        if not result["entities"] or result.get("next_offset") != len(rows):
            raise ValueError("CAD query truncated without a continuation")


def origin_index(binary, source, snapshot, required=False):
    help_text = subprocess.run(
        [binary, "query", "--help"],
        capture_output=True,
        text=True,
        timeout=300,
        check=True,
    ).stdout
    if "--origin-index" not in help_text.split():
        if required:
            raise ValueError("CLI does not advertise query --origin-index")
        return {"mode": "top_level_only", "reason": "unsupported_origin_index"}, None
    result = cli(binary, "query", source, "--layout", "Model", "--origin-index")
    if result["snapshot_version"] != snapshot or result["layout"] != "Model":
        raise ValueError("Origin index snapshot or layout mismatch")
    if result.get("truncated") or result.get("total", len(result["instances"])) != len(
        result["instances"]
    ):
        raise ValueError("Incomplete origin index")
    runs = result.pop("instances")
    return {**result, "mode": "origin_index", "runs": len(runs)}, runs


def marker(attrs):
    if not isinstance(attrs, pikepdf.Dictionary) or set(attrs.keys()) != {
        "/K",
        "/I",
        "/P",
    }:
        raise ValueError("Malformed PDF origin dictionary")
    if not all(isinstance(attrs[key], pikepdf.Name) for key in attrs):
        raise ValueError("Expected PDF name fields")
    uid, kind, part = (str(attrs[key])[1:] for key in ("/I", "/K", "/P"))
    if not re.fullmatch("[a-fA-F0-9]{32}", uid) or not int(uid, 16) or not kind:
        raise ValueError("Invalid instance or kind")
    if not re.fullmatch("[a-fA-F0-9]{8}", part):
        raise ValueError("Invalid part")
    return uid.lower(), kind, int(part, 16)


def read_marks(pdf):
    """Inspect CAD exporter page commands. Do counts an invocation, not visible pixels."""
    marks = defaultdict(lambda: defaultdict(Counter))
    untagged = Counter()
    active = None
    prior = 0
    stack = []
    with pikepdf.open(pdf) as doc:
        if len(doc.pages) != 1:
            raise ValueError("Expected one Model page")
        for args, operator in pikepdf.parse_content_stream(doc.pages[0]):
            op = str(operator)
            if op in {"BMC", "BDC"}:
                if not args:
                    raise ValueError("Missing marked content tag")
                is_origin = str(args[0]) == TAG
                stack.append(is_origin)
                if is_origin:
                    if active is not None or len(args) != 2:
                        raise ValueError("Nested or incomplete origin")
                    uid, kind, part = marker(args[1])
                    active = marks[uid][part]
                    if active and active["kind"] != kind:
                        raise ValueError("Conflicting types for one part")
                    active["kind"] = kind
                    active["spans"] += 1
                    prior = active["paint"]
            elif op == "EMC":
                if not stack:
                    raise ValueError("Unmatched EMC")
                if stack.pop():
                    if prior == active["paint"]:
                        active["empty"] += 1
                    active = None
            elif op in PAINT:
                if active is None:
                    untagged[op] += 1
                else:
                    active["paint"] += 1
                    if op == "Do":
                        active["xobject_calls"] += 1
        if stack:
            raise ValueError("Unclosed marked content")
    return marks, untagged


def mm_factor(units):
    v = units.get("to_mm")
    if units.get("insunits_code") and v and v > 0 and math.isfinite(v):
        return v
    return None


def compare(original, copies, scales, flags):
    if any(v is None for v in scales):
        return {"unavailable": "unknown_units"}
    if len(original) != 1 or not copies:
        return {"unavailable": "missing_or_ambiguous_geometry"}
    source = original[0]
    if flags:
        return {"unavailable": "review_coverage"}
    if source["etype"] not in CURVES or any(c["etype"] not in CURVES for c in copies):
        return {"unavailable": "non_curve_or_mixed_geometry"}
    result = {}
    for metric, power, unit in [("length", 1, "mm"), ("area", 2, "mm2")]:
        if metric == "area" and not all(
            r["closed"] or r["etype"] == "CIRCLE" for r in [source, *copies]
        ):
            result[metric] = {"unavailable": "open_geometry"}
            continue
        if any(r.get(metric) is None for r in [source, *copies]):
            result[metric] = {"unavailable": "missing_measurement"}
            continue
        before = source[metric] * scales[0] ** power
        after = math.fsum(r[metric] for r in copies) * scales[1] ** power
        result[metric] = {
            "source": before,
            "returned": after,
            "delta": after - before,
            "unit": unit,
        }
    return result


def top_level(row):
    return not (
        row.get("block_path")
        or row.get("insert_handle_path")
        or row.get("source_document_id")
    )


def location(handle, row):
    return (
        row.get("source_document_id", 0),
        handle,
        tuple(row.get("insert_handle_path", ())),
        tuple(row.get("block_path", ())),
    )


def resolve_source(raw, uid, candidates):
    """A unique render run proves placement. Geometry needs a separate query match."""
    item = raw.get(uid)
    if not candidates:
        return ("top_level", item, None) if item else ("unresolved", None, None)
    if len(candidates) != 1:
        return "ambiguous", None, None
    run = candidates[0]
    path = run["placements"]
    if len(path) != len(run["insert_handle_path"]) or len(path) != len(
        run["block_path"]
    ):
        raise ValueError("Incomplete placement path")
    if item:
        if path or item["handle"] != run["handle"] or run["lineage_id"] != uid:
            return "ambiguous", None, None
        return "top_level", item, run
    outer = raw.get(path[0]["lineage_id"]) if path else None
    if (
        not outer
        or outer["type"] not in {"INSERT", "MINSERT"}
        or outer["handle"] != path[0]["handle"]
    ):
        return "unresolved", None, None
    return (
        "nested",
        {"type": run["source_type"], "handle": run["handle"], "layer": run["layer"]},
        run,
    )


def attach_output_ids(rows, raw):
    by_handle = {record["handle"]: uid for uid, record in raw.items()}
    if len(by_handle) != len(raw):
        raise ValueError("Ambiguous returned handle")
    for row in rows:
        if top_level(row):
            row["lineage_id"] = by_handle.get(row["handle_hex"])


def reconcile(raw, src, marks, dest, scales, index=None):
    by_location, runs = defaultdict(list), defaultdict(list)
    by_source = defaultdict(lambda: defaultdict(list))
    unassigned = []
    for row in src:
        if top_level(row) or row.get("insert_handle_path"):
            by_location[location(row["handle_hex"], row)].append(row)
    for run in index or ():
        runs[run["instance"]].append(run)
    for row in dest:
        origin = row.get("pdf_origin")
        if not origin or not top_level(row):
            unassigned.append(
                {
                    "handle": row["handle_hex"],
                    "lineage_id": row.get("lineage_id"),
                    "kind": row["etype"],
                    "reason": "no_origin" if not origin else "nested_instance",
                }
            )
        else:
            by_source[origin["instance"]][origin["part"]].append(row)
    rows = []
    for uid in sorted(set(raw) | set(marks) | set(by_source) | set(runs)):
        candidates = runs.get(uid, [])
        binding, item, run = resolve_source(raw, uid, candidates)
        parts, returned = marks.get(uid, {}), by_source.get(uid, {})
        flags = set()
        if item is None:
            flags.add(binding + "_instance")
        elif binding == "nested":
            if not parts:
                flags.add("indexed_without_mark")
        elif item["type"] in {"INSERT", "MINSERT"}:
            flags.add("placement_container")
        elif not parts:
            flags.add(
                "hidden_without_mark"
                if item["layer_hidden"] or item["layer_frozen"]
                else "missing_pdf_mark"
            )
        if index is not None and not candidates and (parts or returned):
            flags.add("not_in_origin_index")
        if (
            run
            and parts
            and sum(0 <= p < run["part_count"] for p in parts) < run["part_count"]
        ):
            flags.add("partial_pdf_marks")
        kinds = {s["kind"] for s in parts.values()}
        fragments, copies = [], []
        for part in sorted(set(parts) | set(returned)):
            stats = parts.get(part)
            group = returned.get(part, [])
            copies.extend(group)
            kinds.update(row["pdf_origin"]["kind"] for row in group)
            issues = []
            if run and not 0 <= part < run["part_count"]:
                issues.append("part_out_of_range")
            if not stats:
                issues.append("import_without_mark")
            else:
                if stats["spans"] > 1:
                    issues.append("repeated_mark")
                if stats["empty"]:
                    issues.append("empty_span")
                if stats["paint"] and not group:
                    issues.append("paint_not_imported")
                if not stats["paint"] and group:
                    issues.append("import_without_paint")
            if len(group) > 1:
                issues.append("multiple_outputs_for_part")
            flags.update(issues)
            fragments.append(
                {
                    "part": part,
                    "pdf": stats,
                    "indexed_paint_match": bool(
                        run
                        and stats
                        and stats["paint"]
                        and stats["spans"] == 1
                        and stats["kind"] == run["kind"]
                        and 0 <= part < run["part_count"]
                        and group
                        and all(r["pdf_origin"]["kind"] == run["kind"] for r in group)
                    ),
                    "issues": issues,
                    "outputs": [
                        {
                            "handle": r["handle_hex"],
                            "lineage_id": r.get("lineage_id"),
                            "origin_kind": r["pdf_origin"]["kind"],
                            "type": r["etype"],
                            "length": r.get("length"),
                            "area": r.get("area"),
                        }
                        for r in group
                    ],
                }
            )
        if len(kinds) > 1:
            flags.add("conflicting_kinds")
        handle = item["handle"] if item else None
        native = by_location.get(location(handle, run or {}), [])
        if run and kinds and kinds != {run["kind"]}:
            flags.add("origin_kind_mismatch")
        if item and kinds and item["type"] not in kinds:
            flags.add("source_kind_changed")
        if len(copies) > 1 and any(r.get("closed") for r in copies):
            flags.add("multiple_boundary_candidates")
        rows.append(
            {
                "id": uid,
                "binding": binding,
                **({"source_path": run} if run else {}),
                **({"candidates": candidates} if candidates and not run else {}),
                "handle": handle,
                "layer": item and item["layer"],
                "source_type": item and item["type"],
                "origin_types": sorted(kinds),
                "source_geometry": [
                    {
                        "type": n["etype"],
                        "source_document_id": n.get("source_document_id"),
                        "length": n.get("length"),
                        "area": n.get("area"),
                    }
                    for n in native
                ],
                "flags": sorted(flags),
                "parts": fragments,
                "geometry": compare(native, copies, scales, flags),
            }
        )
    return rows, unassigned


def binding_counts(rows):
    counts = Counter()
    for key in ("top_level", "nested", "ambiguous", "unresolved"):
        counts[key + "_outputs"] = counts[key + "_pdf_instances"] = 0
    counts["indexed_paint_outputs"] = 0
    for row in rows:
        binding = row["binding"]
        if any(p["pdf"] for p in row["parts"]):
            counts[binding + "_pdf_instances"] += 1
        for part in row["parts"]:
            n = len(part["outputs"])
            counts[binding + "_outputs"] += n
            if part["indexed_paint_match"]:
                counts["indexed_paint_outputs"] += n
    return counts


def analyze(args, *, env=None):
    binary = args.binary
    source = args.source.resolve(strict=True)
    if bool(args.pdf) != bool(args.copy):
        raise ValueError("Supply both --pdf and --copy or neither")
    out = args.out.resolve()
    out.mkdir(exist_ok=True, parents=True)
    if any(out.iterdir()):
        raise ValueError("Use an empty output directory")
    src_meta, src = query(binary, source)
    index_meta, index = origin_index(
        binary, source, src_meta["snapshot_version"], args.require_index
    )
    if index is None:
        print("CLI lacks --origin-index. Auditing top-level IDs only.", file=sys.stderr)
    raw = raw_entities(binary, source)
    render = imported = None
    if args.pdf:
        pdf, copy = args.pdf.resolve(strict=True), args.copy.resolve(strict=True)
    else:
        pdf, copy = out / "model.pdf", out / "copy.dwg"
        render = cli(binary, "render", source, "--layout", "Model", "-o", pdf, env=env)
        scale = render["pages"][0].get("model_mm_per_paper_mm")
        # 1-to-1 BDC/EMC mark <-> pdf.import trace reconciliation requires unrecovered visual strokes.
        options = {"mode": "visual", "useSourceIdentity": True, "scale": scale or "paper"}
        imported = evaluate(
            binary,
            out,
            f'cad.importPdf("model.pdf","copy.dwg",{json.dumps(options)})',
            env=env,
        )
        if imported["truncated_entities"]:
            raise TruncatedImport("Truncated PDF import")
        if not imported["use_source_identity"]:
            raise ValueError("Incomplete identity import")
    marks, untagged = read_marks(pdf)
    dst_meta, dest = query(binary, copy)
    attach_output_ids(dest, raw_entities(binary, copy))
    for path, meta in ((source, src_meta), (copy, dst_meta)):
        current = cli(binary, "query", path, "--layout", "Model", "--limit", "1")
        if meta["snapshot_version"] != current["snapshot_version"]:
            raise ValueError(f"Drawing changed during audit: {path.name}")
    units = [meta["units"] for meta in (src_meta, dst_meta)]
    rows, unassigned = reconcile(
        raw, src, marks, dest, list(map(mm_factor, units)), index
    )
    counts = Counter(flag for row in rows for flag in row["flags"])
    counts.update(binding_counts(rows))
    for flag in (
        "missing_pdf_mark",
        "empty_span",
        "repeated_mark",
        "paint_not_imported",
        "multiple_outputs_for_part",
        "unresolved_instance",
        "ambiguous_instance",
        "indexed_without_mark",
        "not_in_origin_index",
        "part_out_of_range",
        "partial_pdf_marks",
        "origin_kind_mismatch",
        "import_without_mark",
    ):
        counts.setdefault(flag, 0)
    counts["native_objects"] = len(raw)
    counts["pdf_instances"] = len(marks)
    counts["returned_entities"] = len(dest)
    counts["returned_with_lineage"] = sum(bool(row.get("lineage_id")) for row in dest)
    counts["unassigned_outputs"] = len(unassigned)
    counts["unmarked_paint_ops"] = sum(untagged.values())
    counts["empty_spans_total"] = sum(
        s["empty"] for parts in marks.values() for s in parts.values()
    )
    counts["repeated_spans_total"] = sum(
        s["spans"] - 1 for parts in marks.values() for s in parts.values()
    )
    counts["unimported_painted_parts"] = sum(
        "paint_not_imported" in p["issues"] for row in rows for p in row["parts"]
    )
    for metric in ["length", "area"]:
        matched = Counter(
            r["binding"] for r in rows if "delta" in r["geometry"].get(metric, {})
        )
        counts[metric + "_compared"] = sum(matched.values())
        for scope in ("top_level", "nested"):
            counts[f"{scope}_{metric}_compared"] = matched[scope]
    fields = (
        "snapshot_version",
        "degraded",
        "degraded_reasons",
        "invalid_entities_skipped",
        "depth_truncated_count",
        "missing_shx_fonts",
        "missing_xref_blocks",
    )
    data = {
        "summary": counts,
        "origin_index": index_meta,
        "source": source.name,
        "pdf": pdf.name,
        "copy": copy.name,
        "source_units": units[0],
        "returned_units": units[1],
        "queries": [
            {k: meta[k] for k in fields if k in meta} for meta in (src_meta, dst_meta)
        ],
        "plot": render and render["pages"][0],
        "plot_warnings": render and render.get("degraded_reasons"),
        "import": imported
        and {
            k: imported.get(k)
            for k in (
                "source_entities",
                "unattributed_entities",
                "unsupported_shadings",
                "unsupported_patterns",
                "scale_source",
            )
        },
        "unmarked_paint_ops": untagged,
        "unassigned_outputs": unassigned,
        "entities": rows,
    }
    return data


class TruncatedImport(ValueError):
    """The importer exhausted its entity budget before finishing the page."""


def run(args):
    data = analyze(args)
    report = args.out.resolve() / "audit.json"
    report.write_text(
        json.dumps(data, ensure_ascii=False, allow_nan=False), encoding="utf-8"
    )
    print(
        json.dumps(
            {"report": str(report), "summary": data["summary"]}, ensure_ascii=False
        )
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--bin", dest="binary", default="maiyulao-cad")
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument(
        "--require-index",
        action="store_true",
        help="Reject a legacy CLI without --origin-index",
    )
    parser.add_argument("--pdf", type=Path, help="Existing one-page layered Model PDF")
    parser.add_argument(
        "--copy", type=Path, help="Existing Model copy imported with useSourceIdentity"
    )
    try:
        run(parser.parse_args())
    except (
        ValueError,
        KeyError,
        OSError,
        subprocess.SubprocessError,
        pikepdf.PdfError,
    ) as error:
        sys.exit(f"Audit failed: {error}")


if __name__ == "__main__":
    main()
