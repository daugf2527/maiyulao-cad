"""Reduce tagged Model exports and verify each candidate against the CAD CLI."""

import json
import shutil
import subprocess
import tempfile
from collections import defaultdict, deque
from pathlib import Path

import pdf_entity_audit as audit
import pikepdf as pdf

CODES = {1: "unsupported_patterns", 2: "unsupported_shadings"}
ERRORS = (
    ValueError,
    KeyError,
    IndexError,
    OSError,
    subprocess.SubprocessError,
    pdf.PdfError,
)
BRANCH = "pdf_ingest.rs::resolve_paint → draw_path"
PATH_OPS = {"m", "l", "c", "h", "re", "v", "y"}


def strict_edit(result):
    return (
        result["published"]
        and result["readback_verified"]
        and not result["degraded"]
        and not result["lossy_entities_count"]
        and not result["omitted_arch_records"]
    )


def convert(binary, source, path, scale):
    # Match pdf_entity_audit.py's unrecovered 1-to-1 mark reconciliation baseline.
    opts = json.dumps({"mode": "visual", "useSourceIdentity": True, "scale": scale})
    output = path.with_suffix(".dwg")
    result = audit.evaluate(
        binary,
        path.parent,
        f"cad.importPdf({json.dumps(path.name)},{json.dumps(output.name)},{opts})",
    )
    if result["truncated_entities"] or not result["use_source_identity"]:
        raise ValueError("Incomplete probe import")
    obj = audit.cli(
        binary,
        "query",
        source,
        "--layout",
        "Model",
        "--origin-index",
        "--returned",
        output,
    )
    rows = obj["returned"]["outputs"]
    if (
        len(rows) != result["source_entities"]
        or result["unattributed_entities"]
        or obj["depth_truncated_count"]
        or obj["cycle_refs_count"]
        or any(
            r["status"] != "matched" or not r.get("origin") or not r.get("lineage_id")
            for r in rows
        )
    ):
        raise ValueError("Incomplete probe lineage")
    ids = {
        (r["origin"]["instance"], r["origin"]["kind"], r["origin"]["part"])
        for r in rows
    }
    return ids, {k: result[k] for k in (*CODES.values(), "source_entities")}


def pattern_segment(segment):
    # Restrict extraction to the exporter’s independent save/matrix/fill/restore form.
    names = [str(x.operator) for x in segment]
    if names[:5] != ["BDC", "q", "cm", "cs", "scn"] or names[-2:] != ["Q", "EMC"]:
        return None
    if names[-3] not in ("f", "f*") or not names[5:-3] or set(names[5:-3]) - PATH_OPS:
        return None
    if str(segment[3].operands[0]) != "/Pattern" or len(segment[4].operands) != 1:
        return None
    return str(segment[4].operands[0])


def write_pair(doc, segment, pattern, name, folder):
    page = doc.pages[0]
    solid = pdf.parse_content_stream(doc.make_stream(b"0 0 0 rg"))
    for variant, commands in (
        ("original", segment),
        ("solid", segment[:3] + solid + segment[5:]),
    ):
        with pdf.new() as dst:
            new = dst.add_blank_page()
            new.MediaBox = pdf.Array(list(page.MediaBox))
            new.Resources = pdf.Dictionary()
            if variant == "original":
                new.Resources.Pattern = pdf.Dictionary(
                    {name: dst.copy_foreign(doc.make_indirect(pattern))}
                )
            new.Contents = dst.make_stream(pdf.unparse_content_stream(commands))
            dst.save(folder / (variant + ".pdf"))


def extract(path, targets, folder):
    """One example per paint class, never attribute other instances from totals."""
    cases = {}
    with pdf.open(path) as doc:
        page = doc.pages[0]
        ops = pdf.parse_content_stream(page)
        for i, (args, operator) in enumerate(ops):
            if str(operator) != "BDC" or str(args[0]) != audit.TAG:
                continue
            key = audit.marker(args[1])
            if key not in targets or key[1] != "HATCH":
                continue
            end = next(
                (j for j in range(i + 1, len(ops)) if str(ops[j].operator) == "EMC"),
                len(ops),
            )
            segment = ops[i : end + 1]
            name = pattern_segment(segment)
            if not name:
                continue
            pattern = page.Resources.Pattern[name]
            pt = int(pattern.PatternType)
            if pt not in CODES or pt in cases:
                continue
            dest = folder / CODES[pt]
            dest.mkdir()
            write_pair(doc, segment, pattern, name, dest)
            cases[pt] = key
            if len(cases) == len(CODES):
                break
    return cases


def probe(binary, source, path, scale, key):
    marks, other = audit.read_marks(path)
    uid, kind, part = key
    if other or list(marks) != [uid] or list(marks[uid]) != [part]:
        raise ValueError("Not a single tagged fragment")
    mark = marks[uid][part]
    if mark["spans"] != 1 or mark["paint"] != 1 or mark["kind"] != kind:
        raise ValueError("Unexpected fragment content")
    ids, counts = convert(binary, source, path, scale)
    return {**counts, "returned": key in ids}


def verify(binary, source, folder, scale, key):
    return {
        v: probe(binary, source, folder / (v + ".pdf"), scale, key)
        for v in ("original", "solid")
    }


def confirmed(stats, code, pair):
    a, b = pair["original"], pair["solid"]
    return (
        stats[code] > 0
        and not a["returned"]
        and a[code] == 1
        and sum(a[k] for k in CODES.values()) == 1
        and a["source_entities"] == 0
        and b["returned"]
        and b["source_entities"] > 0
        and not any(b[k] for k in CODES.values())
    )


def reproduce(binary, source, report, folder):
    targets = {}
    for row in report["entities"]:
        run = row.get("source_path")
        if not run or run["kind"] != "HATCH" or run["xref_depth"]:
            continue
        for part in row["parts"]:
            if (
                part["issues"] == ["paint_not_imported"]
                and part["pdf"]["kind"] == run["kind"]
            ):
                targets[row["id"], run["kind"], part["part"]] = run
    if not targets:
        return []
    scale = report["plot"].get("model_mm_per_paper_mm") or "paper"
    cases = []
    for pt, key in extract(
        source.parent / "audit" / "model.pdf", targets, folder
    ).items():
        code = CODES[pt]
        dest = folder / code
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            for path in dest.glob("*.pdf"):
                shutil.copyfile(path, work / path.name)
            checks = verify(binary, source, work, scale, key)
        ok = confirmed(report["import"], code, checks)
        run = targets[key]
        cases.append(
            {
                "key": list(key),
                "signal": code,
                "scale": scale,
                "handle": run["handle"],
                "placements": run["placements"],
                "lineage_id": run["lineage_id"],
                "checks": checks,
                "confirmed": ok,
                "function": BRANCH if ok else None,
            }
        )
    return cases


def same_failure(binary, source, case):
    """Re-export the reduced DWG, then require both the full and isolated failure."""
    key = tuple(case["key"])
    index = audit.cli(
        binary, "query", source, "--origin-index", "--source", "instance:" + key[0]
    )
    matches = index["instances"]
    if len(matches) != 1 or any(
        matches[0][k] != case[k] for k in ("placements", "handle", "lineage_id")
    ):
        return False
    folder = source.parent
    path = folder / "model.pdf"
    page = audit.cli(binary, "render", source, "--layout", "Model", "-o", path)[
        "pages"
    ][0]
    scale = page.get("model_mm_per_paper_mm") or "paper"
    marks, _ = audit.read_marks(path)
    mark = marks.get(key[0], {}).get(key[2])
    if not mark or mark["spans"] != 1 or mark["kind"] != key[1]:
        return False
    ids, counts = convert(binary, source, path, scale)
    code = case["signal"]
    if key in ids or not counts[code]:
        return False
    selected = extract(path, {key}, folder)
    if not any(CODES[pt] == code for pt in selected):
        return False
    return confirmed(counts, code, verify(binary, source, folder / code, scale, key))


def delete_group(binary, current, tmp, handles):
    # The engine keeps block definitions and tables, and vetoes unsafe edits.
    shutil.copyfile(current, tmp / "src.dwg")
    reply = audit.evaluate(
        binary,
        tmp,
        'cad.open("src.dwg",{layout:"Model"}).beginEdit().delete('
        + json.dumps(handles, separators=(",", ":"))
        + ').commit("candidate.dwg")',
    )
    if not strict_edit(reply) or reply["impact_summary"]["removed_count"] != len(
        handles
    ):
        raise ValueError("Unverified deletion")
    return tmp / "candidate.dwg"


def reduce_dwg(binary, source, case, dest, attempts):
    """Budgeted reduction. Never claim global minimum or detach a dependency."""
    raw = audit.raw_entities(binary, source)
    root = case["placements"][0]["handle"] if case["placements"] else case["handle"]
    groups = defaultdict(list)
    handles = {row["handle"] for row in raw.values()}
    if root not in handles or len(handles) != len(raw):
        raise ValueError("No unique Model root")
    for row in raw.values():
        if row["handle"] != root:
            groups[row["type"]].append(row["handle"])
    chunks = sorted(groups.values(), key=len, reverse=True)
    queue = deque([[h for chunk in chunks for h in chunk]]) if chunks else deque()
    current = source
    history = []
    while queue and len(history) < attempts:
        chunk = queue.popleft()
        accepted = False
        with tempfile.TemporaryDirectory() as wd:
            try:
                candidate = delete_group(binary, current, Path(wd), chunk)
                remaining = {
                    row["handle"]
                    for row in audit.raw_entities(binary, candidate).values()
                }
                if remaining == handles.difference(chunk) and same_failure(
                    binary, candidate, case
                ):
                    shutil.copyfile(candidate, dest)
                    current, handles, accepted = dest, remaining, True
                reason = "kept" if accepted else "predicate_changed"
            except subprocess.TimeoutExpired:
                reason = "timeout"
            except ERRORS as exc:
                reason = (
                    str(exc)[:240]
                    if isinstance(exc, audit.CliFailure)
                    else type(exc).__name__
                )
        if not accepted and len(chunk) > 1:
            if not history and len(chunks) > 1:
                queue.extend(chunks)
            else:
                mid = len(chunk) // 2
                queue.extend([chunk[:mid], chunk[mid:]])
        history.append({"remove": len(chunk), "result": reason})
    return {
        "before": len(raw),
        "after": len(handles),
        "reproduced": current != source,
        "budget_exhausted": bool(queue),
        "attempts": history,
    }
