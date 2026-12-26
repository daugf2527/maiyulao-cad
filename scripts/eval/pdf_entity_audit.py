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


def cli(binary, *args):
    proc = subprocess.run(
        [binary, *args, "--json"],
        capture_output=True,
        text=True,
        timeout=300,
        check=False,
    )
    if proc.returncode:
        raise ValueError((proc.stdout + proc.stderr)[-2000:])
    reply = json.loads(proc.stdout)
    if not reply.get("ok"):
        raise ValueError(str(reply)[:1000])
    return reply.get("result", reply)


def evaluate(binary, folder, expression):
    return cli(binary, "eval", "--workspace", folder, "--code", "return " + expression)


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
    return not row.get("block_path") and not row.get("source_document_id")


def reconcile(raw, src, marks, dest, scales):
    by_handle = defaultdict(list)
    by_source = defaultdict(lambda: defaultdict(list))
    unassigned = []
    for row in src:
        if top_level(row):
            by_handle[row["handle_hex"]].append(row)
    for row in dest:
        origin = row.get("pdf_origin")
        if not origin or not top_level(row):
            unassigned.append(
                {
                    "handle": row["handle_hex"],
                    "kind": row["etype"],
                    "reason": "no_origin" if not origin else "nested_instance",
                }
            )
        else:
            by_source[origin["instance"]][origin["part"]].append(row)
    rows = []
    for uid in sorted(set(raw) | set(marks) | set(by_source)):
        item = raw.get(uid)
        parts, returned = marks.get(uid, {}), by_source.get(uid, {})
        flags = set()
        if item is None:
            flags.add("unresolved_instance")
        elif item["type"] == "INSERT":
            flags.add("placement_container")
        elif not parts:
            flags.add(
                "hidden_without_mark"
                if item["layer_hidden"] or item["layer_frozen"]
                else "missing_pdf_mark"
            )
        kinds = {s["kind"] for s in parts.values()}
        fragments, copies = [], []
        for part in sorted(set(parts) | set(returned)):
            stats = parts.get(part)
            group = returned.get(part, [])
            copies.extend(group)
            kinds.update(row["pdf_origin"]["kind"] for row in group)
            issues = []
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
                    "issues": issues,
                    "outputs": [
                        {
                            "handle": r["handle_hex"],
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
        native = by_handle.get(handle, [])
        if item and kinds and item["type"] not in kinds:
            flags.add("source_kind_changed")
        if len(copies) > 1 and any(r.get("closed") for r in copies):
            flags.add("multiple_boundary_candidates")
        rows.append(
            {
                "id": uid,
                "handle": handle,
                "layer": item and item["layer"],
                "source_type": item and item["type"],
                "origin_types": sorted(kinds),
                "source_geometry": [
                    {
                        "type": n["etype"],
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


def run(args):
    binary = args.binary
    source = args.source.resolve(strict=True)
    if bool(args.pdf) != bool(args.copy):
        raise ValueError("Supply both --pdf and --copy or neither")
    out = args.out.resolve()
    out.mkdir(exist_ok=True, parents=True)
    if any(out.iterdir()):
        raise ValueError("Use an empty output directory")
    src_meta, src = query(binary, source)
    raw = raw_entities(binary, source)
    render = imported = None
    if args.pdf:
        pdf, copy = args.pdf.resolve(strict=True), args.copy.resolve(strict=True)
    else:
        pdf, copy = out / "model.pdf", out / "copy.dwg"
        render = cli(binary, "render", source, "--layout", "Model", "-o", pdf)
        scale = render["pages"][0].get("model_mm_per_paper_mm")
        options = {"useSourceIdentity": True, "scale": scale or "paper"}
        imported = evaluate(
            binary, out, f'cad.importPdf("model.pdf","copy.dwg",{json.dumps(options)})'
        )
        if not imported["use_source_identity"] or imported["truncated_entities"]:
            raise ValueError("Incomplete identity import")
    marks, untagged = read_marks(pdf)
    dst_meta, dest = query(binary, copy)
    if (
        src_meta["snapshot_version"]
        != cli(binary, "query", source, "--layout", "Model", "--limit", "1")[
            "snapshot_version"
        ]
    ):
        raise ValueError("Source changed during audit")
    units = [meta["units"] for meta in (src_meta, dst_meta)]
    rows, unassigned = reconcile(raw, src, marks, dest, list(map(mm_factor, units)))
    counts = Counter(flag for row in rows for flag in row["flags"])
    for flag in (
        "missing_pdf_mark",
        "empty_span",
        "repeated_mark",
        "paint_not_imported",
        "multiple_outputs_for_part",
        "unresolved_instance",
        "import_without_mark",
    ):
        counts.setdefault(flag, 0)
    counts["native_objects"] = len(raw)
    counts["pdf_instances"] = len(marks)
    counts["returned_entities"] = len(dest)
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
        counts[metric + "_compared"] = sum(
            "delta" in r["geometry"].get(metric, {}) for r in rows
        )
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
    report = out / "audit.json"
    report.write_text(
        json.dumps(data, ensure_ascii=False, allow_nan=False), encoding="utf-8"
    )
    print(json.dumps({"report": str(report), "summary": counts}, ensure_ascii=False))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--bin", dest="binary", default="maiyulao-cad")
    parser.add_argument("--out", required=True, type=Path)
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
