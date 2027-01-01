#!/usr/bin/env python3
"""PDF -> DWG structure recovery matrix (#920).

`pdf_native_blocks_dims` in `four_dim_takeoff_pdf_suite.py` imports the exported PDF using the
unified default `mode: "recover"` + `useSourceIdentity: true` (matching CLI
`import-pdf in.pdf -o out.dwg` and JS `cad.importPdf`).  Counting INSERT / DIMENSION entities is also not
enough: two references of one block that come back as two different blocks keep the count but
lose the shared definition an editor relies on.

This module compares every import path on the same basis:

* one export per source, always the `Model` layout, imported from explicit page 1;
* four variants: `visual` (the picture baseline), `recover` trusting the source identity marks,
  `recover` with the marks ignored (how a PDF without a trusted source identity is treated) and
  the CLI default;
* the source identity availability each import reports (`use_source_identity` and
  `source_entities`);
* name-invariant structure metrics read back from the reopened DWG: block placements (top level,
  all depths and nesting depth), the shared-definition partition, attribute tag/value multiset,
  ordinary dimension types and dimensional constraints.

A failure that stops the whole row (the source query, the PDF export) still fills every variant
with an error cell tagged by its stage, so the summary counts it instead of dropping the row.

The matrix is reported next to the ledger and does not change the `pdf-dwg` tally: the recover
results of the existing diff samples have not been reviewed, so the ratchet baseline stays as it
is until they are (see #920).
"""
from __future__ import annotations

import json
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable

Runner = Callable[[list[str]], tuple[int, dict[str, Any], str]]
EvalFn = Callable[[Path, str], tuple[int, Any, str]]

STRUCTURE_LAYOUT = "Model"
STRUCTURE_PAGE = 1
QUERY_PAGE_ROWS = 1000
# Reserved layers AutoCAD keeps dimensional constraints on. Mirrors
# `cad-scene-ir::explode::is_constraint_dimension_layer` (the predicate behind
# `is_constraint_dimension` / `is_blockless_dimension`), so both sides classify a row the same
# way: a base name in any ASCII case, optionally followed by a numbered-variant suffix
# (empty, ASCII digits, or `_` plus ASCII digits).
CONSTRAINT_LAYER_BASES = ("*layernamefordynamicconstraint", "*adsk_constraints")
_ASCII_DIGITS = frozenset("0123456789")
METRICS = ("instances", "sharing", "attributes", "dimension_types", "constraints")
# Where a row-level failure happened; each one fails every variant of the row.
STAGE_SOURCE_QUERY = "source_query"
STAGE_EXPORT = "export"
_ERR_CHARS = 240


@dataclass(frozen=True)
class ImportVariant:
    """One PDF import path; `js_options is None` means the CLI default."""

    name: str
    js_options: dict[str, Any] | None


VARIANTS: tuple[ImportVariant, ...] = (
    ImportVariant("visual", {"page": STRUCTURE_PAGE, "scale": "paper", "mode": "visual"}),
    ImportVariant(
        "recover_source_identity",
        {"page": STRUCTURE_PAGE, "scale": "paper", "mode": "recover", "useSourceIdentity": True},
    ),
    ImportVariant(
        "recover_identity_ignored",
        {"page": STRUCTURE_PAGE, "scale": "paper", "mode": "recover", "useSourceIdentity": False},
    ),
    ImportVariant("cli_default", None),
)


def _is_constraint_layer_variant_suffix(suffix: str) -> bool:
    """Empty, or ASCII digits with an optional single leading `_` (`2`, `_1`)."""
    digits = suffix.removeprefix("_")
    return suffix == "" or (digits != "" and all(ch in _ASCII_DIGITS for ch in digits))


def _ascii_lower(text: str) -> str:
    # Rust's `to_ascii_lowercase`: `str.lower()` would also fold non-ASCII letters such as
    # KELVIN SIGN (U+212A) to `k` and accept names the Rust predicate rejects.
    return "".join(chr(ord(ch) + 32) if "A" <= ch <= "Z" else ch for ch in text)


def is_constraint_layer(layer: Any) -> bool:
    low = _ascii_lower(str(layer or "").strip())
    return any(
        low.startswith(base) and _is_constraint_layer_variant_suffix(low[len(base):])
        for base in CONSTRAINT_LAYER_BASES
    )


def page_rows(runner: Runner, base_args: list[str], key: str) -> tuple[list[dict[str, Any]], bool, str | None]:
    """Read every row of a paged `query`; `complete` is False whenever any row may be missing."""
    rows: list[dict[str, Any]] = []
    offset = 0
    while True:
        rc, payload, err = runner([*base_args, "--offset", str(offset), "--limit", str(QUERY_PAGE_ROWS)])
        if rc != 0:
            return rows, False, (err or f"exit {rc}")[:_ERR_CHARS]
        part = payload.get(key)
        if not isinstance(part, list):
            return rows, False, f"query returned no `{key}` array"
        rows.extend(r for r in part if isinstance(r, dict))
        nxt = payload.get("next_offset")
        if nxt is None:
            return rows, not payload.get("truncated", False), None
        if type(nxt) is not int or nxt <= offset or not part:
            return rows, False, f"pagination did not advance past offset {offset}"
        offset = nxt


def structure_snapshot(runner: Runner, path: Path) -> dict[str, Any]:
    """Block placements and dimensions of the `Model` layout, hidden layers included."""
    base = ["query", "--allow-external-xrefs", str(path), "--layout", STRUCTURE_LAYOUT, "--include-hidden", "--json"]
    inserts, ins_done, ins_err = page_rows(runner, [*base, "--type", "INSERT", "--instances"], "instances")
    dims, dim_done, dim_err = page_rows(runner, [*base, "--type", "DIMENSION", "--include-points"], "entities")
    return {
        "inserts": inserts,
        "dimensions": dims,
        "complete": ins_done and dim_done,
        "error": ins_err or dim_err,
    }


def structure_signature(inserts: list[dict[str, Any]], dims: list[dict[str, Any]]) -> dict[str, Any]:
    """Name- and coordinate-invariant structure of one drawing.

    Recovered blocks get synthetic names and paper-scale coordinates, so only relations are
    compared: how many placements share each definition, at which depth, with which attributes.
    """
    depths = [len(r.get("insert_handle_path") or ()) or 1 for r in inserts]
    per_block = Counter(str(r.get("block_name") or "") for r in inserts)
    attributes = Counter(
        (str(tag), str(value))
        for r in inserts
        for tag, value in (r.get("attribs") or {}).items()
    )
    dim_types: Counter[str] = Counter()
    constraints: Counter[str] = Counter()
    for row in dims:
        kind = str((row.get("dimension") or {}).get("dimension_type") or "unknown")
        (constraints if is_constraint_layer(row.get("layer")) else dim_types)[kind] += 1
    return {
        "placements": len(inserts),
        "top_level": sum(1 for d in depths if d == 1),
        "max_depth": max(depths, default=0),
        "definitions": len(per_block),
        "sharing": sorted(per_block.values(), reverse=True),
        "attributes": sorted([tag, value, n] for (tag, value), n in attributes.items()),
        "dimension_types": dict(sorted(dim_types.items())),
        "constraints": dict(sorted(constraints.items())),
    }


def has_structure(sig: dict[str, Any]) -> bool:
    return bool(sig["placements"] or sig["dimension_types"] or sig["constraints"])


def compare_structure(source: dict[str, Any], output: dict[str, Any]) -> dict[str, Any]:
    """Equal counts are necessary but never sufficient: every relation must match."""
    shape = ("placements", "top_level", "max_depth")
    checks = {
        "instances": all(source[k] == output[k] for k in shape),
        "sharing": source["sharing"] == output["sharing"],
        "attributes": source["attributes"] == output["attributes"],
        "dimension_types": source["dimension_types"] == output["dimension_types"],
        "constraints": source["constraints"] == output["constraints"],
    }
    return {"checks": checks, "equivalent": all(checks.values())}


def _import_facts(result: dict[str, Any]) -> dict[str, Any]:
    used = bool(result.get("use_source_identity"))
    attributed = int(result.get("source_entities") or 0)
    return {
        "mode": result.get("mode"),
        "page": result.get("page"),
        "page_count": result.get("page_count"),
        "use_source_identity": used,
        "source_entities": attributed,
        "identity_available": used and attributed > 0,
    }


def _js_imports(eval_fn: EvalFn, work: Path, pdf_name: str) -> dict[str, dict[str, Any]]:
    plan = [[v.name, f"struct_{v.name}.dwg", v.js_options] for v in VARIANTS if v.js_options is not None]
    code = (
        f"const plan = {json.dumps(plan)};\n"
        "const out = {};\n"
        "for (const [name, file, opts] of plan) {\n"
        f"  try {{ out[name] = cad.importPdf({json.dumps(pdf_name)}, file, opts); }}\n"
        "  catch (e) { out[name] = { error: String((e && e.message) || e) }; }\n"
        "}\n"
        "return out;"
    )
    rc, result, err = eval_fn(work, code)
    if rc != 0 or not isinstance(result, dict):
        return {name: {"error": (err or f"eval exit {rc}")[:_ERR_CHARS]} for name, _, _ in plan}
    return {name: _import_result(result.get(name), "no import result") for name, _, _ in plan}


def _import_result(result: Any, missing: str) -> dict[str, Any]:
    """An import result is a JSON object; anything else is a failed import, never a crash."""
    if isinstance(result, dict) and result:
        return result
    return {"error": missing if not result else f"import returned {type(result).__name__}, expected an object"}


def _cli_import(runner: Runner, pdf: Path, out: Path) -> dict[str, Any]:
    rc, payload, err = runner(["import-pdf", str(pdf), "--layout", f"Page {STRUCTURE_PAGE}", "-o", str(out), "--json"])
    if rc != 0:
        return {"error": (err or f"exit {rc}")[:_ERR_CHARS]}
    return _import_result(payload, "import-pdf returned no import result")


def _failed_row(stage: str, error: str, **fields: Any) -> dict[str, Any]:
    """A row whose whole run stopped at `stage`: every variant gets the same error cell."""
    message = error[:_ERR_CHARS]
    return {
        "layout": STRUCTURE_LAYOUT,
        "page": STRUCTURE_PAGE,
        **fields,
        "stage": stage,
        "error": message,
        "variants": {v.name: {"stage": stage, "error": message, "equivalent": False} for v in VARIANTS},
    }


def _variant_row(runner: Runner, result: dict[str, Any], out: Path, source_sig: dict[str, Any]) -> dict[str, Any]:
    if result.get("error"):
        return {"error": str(result["error"])[:_ERR_CHARS]}
    facts = _import_facts(result)
    if facts["page"] != STRUCTURE_PAGE:
        return {**facts, "error": f"imported page {facts['page']}, expected {STRUCTURE_PAGE}"}
    if not out.is_file():
        return {**facts, "error": "import reported success without writing the DWG"}
    snap = structure_snapshot(runner, out)
    sig = structure_signature(snap["inserts"], snap["dimensions"])
    verdict = compare_structure(source_sig, sig)
    complete = snap["complete"]
    return {
        **facts,
        "signature": sig,
        "complete": complete,
        "checks": verdict["checks"],
        "equivalent": complete and verdict["equivalent"],
        "error": snap["error"],
    }


def evaluate_structure_recovery(runner: Runner, eval_fn: EvalFn, source: Path, work: Path) -> dict[str, Any] | None:
    """One row per source drawing that has blocks or dimensions in `Model`; None otherwise."""
    work.mkdir(parents=True, exist_ok=True)
    src_snap = structure_snapshot(runner, source)
    if src_snap["error"]:
        # Whether the source has structure is unknown, so the row is kept and fails every variant.
        return _failed_row(STAGE_SOURCE_QUERY, src_snap["error"])
    source_sig = structure_signature(src_snap["inserts"], src_snap["dimensions"])
    if not has_structure(source_sig):
        return None
    facts = {"source": source_sig, "source_complete": src_snap["complete"]}
    pdf = work / "struct.pdf"
    rc, _, err = runner(["render", "--allow-external-xrefs", str(source), "--layout", STRUCTURE_LAYOUT, "-o", str(pdf), "--json"])
    if rc != 0:
        return _failed_row(STAGE_EXPORT, err or f"export exit {rc}", **facts)
    if not pdf.is_file():
        return _failed_row(STAGE_EXPORT, "export reported success without writing the PDF", **facts)
    row: dict[str, Any] = {"layout": STRUCTURE_LAYOUT, "page": STRUCTURE_PAGE, **facts, "variants": {}}
    results = _js_imports(eval_fn, work, pdf.name)
    results["cli_default"] = _cli_import(runner, pdf, work / "struct_cli_default.dwg")
    for variant in VARIANTS:
        out = work / f"struct_{variant.name}.dwg"
        cell = _variant_row(runner, _import_result(results.get(variant.name), "not run"), out, source_sig)
        if not src_snap["complete"]:
            cell["equivalent"] = False
        row["variants"][variant.name] = cell
    return row


def summarize_structure_rows(rows: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    """Per variant: how many samples ran, kept every relation, had a trusted identity, failed.

    Every row is a sample of every variant. A row that stopped before its variants ran
    (`row["error"]`) counts in `row_errors` and, when it carries no cell for the variant, as an
    error of that variant too, so a source that failed outright is never dropped from the totals.
    """
    summary: dict[str, dict[str, Any]] = {}
    for variant in VARIANTS:
        acc = {"samples": 0, "equivalent": 0, "identity_available": 0, "errors": 0, "row_errors": 0,
               "mismatch": {m: 0 for m in METRICS}}
        for row in rows:
            acc["row_errors"] += int(bool(row.get("error")))
            variants = row.get("variants")
            cell = variants.get(variant.name) if isinstance(variants, dict) else None
            acc["samples"] += 1
            if not isinstance(cell, dict):
                acc["errors"] += 1
                continue
            acc["equivalent"] += int(bool(cell.get("equivalent")))
            acc["identity_available"] += int(bool(cell.get("identity_available")))
            if cell.get("error") or "checks" not in cell:
                acc["errors"] += 1
                continue
            for metric, ok in cell["checks"].items():
                acc["mismatch"][metric] += int(not ok)
        summary[variant.name] = acc
    return summary
