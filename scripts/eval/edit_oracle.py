#!/usr/bin/env python3
"""Independent ezdxf spot check of verified edits (second-layer oracle).

For each sample in the fixed manifest (default tests/fixtures/edit_oracle_samples.json) the
script materializes the source drawing (`annotate --create` from examples/*.json, or a copy of
a repository fixture), lets ezdxf pick the target entity on the source with the sample's
selector (never the candidate binary's query results), runs one `set` edit through
`annotate --edit` with `expected_old` and `expected_changes`, and reads source and output
with ezdxf. ezdxf shares no code with the editor's reader and writer.

It applies a few semantic checks, not a field-by-field comparison (a field-by-field diff of a
single-entity edit reports dozens of handles whose default values merely became explicit):

  target_value          the target field equals the expected new value
  handle_set            Model handle sets differ by exactly the declared added/removed (none)
  undeclared_unchanged  every other Model entity keeps dxftype, layer, TEXT text,
                        INSERT block name and ATTRIB values
  audit_errors          ezdxf audit() of the output reports no errors (fixes are allowed:
                        torture_master.dxf itself needs audit fixes)

These checks are the independent oracle (basis "independent_ezdxf"). The editor's own
closed-world result comes from readback handle sets cross-checked with `diff`, which share the
reader with the writer; it is only an invariant and is reported separately under `invariants`
(edit_published).

The default mode runs every sample as DXF. ezdxf cannot read DWG, so --dwg runs only the
samples whose `formats` contain "dwg": the source and the output are written as DWG, the ODA
File Converter (scripts/oracle_eval.py oda_convert, binary from $ODA_BIN) turns both into
DXF, and ezdxf selects the target on the converted source and applies the same checks to the
two converted files (basis "independent_ezdxf_via_oda"). A failed conversion fails the sample
through an extra `oda_convert` check; a missing converter exits 2 instead of passing.

Reports stay local (default .oracle_eval/edit_oracle/report.json, gitignored).

Usage:
  python scripts/eval/edit_oracle.py [--cli <binary>] [--samples <json>] [--out <dir>] [--only <id>]
  ODA_BIN=<ODAFileConverter> python scripts/eval/edit_oracle.py --dwg [--out <dir>]
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

import ezdxf

import common

SAMPLES = common.REPO / "tests" / "fixtures" / "edit_oracle_samples.json"
DEFAULT_OUT = common.OUT / "edit_oracle"
BASIS = "independent_ezdxf"
ODA_BASIS = "independent_ezdxf_via_oda"
SOURCE_KINDS = ("create", "fixture")
FORMATS = ("dxf", "dwg")
SELECT_KEYS = {"handle", "etype", "layer", "text", "attrib", "index"}
STDERR_TAIL_BYTES = 2000
# Mismatching handles listed in undeclared_unchanged details; the count is always reported.
DETAIL_LIMIT = 20


def load_samples(path: Path) -> list[dict]:
    data = json.loads(Path(path).read_text(encoding="utf-8"))
    if data.get("version") != 1 or not isinstance(data.get("samples"), list):
        raise ValueError(f"{path}: expected {{'version': 1, 'samples': [...]}}")
    samples = data["samples"]
    ids = [s["id"] for s in samples]
    if len(ids) != len(set(ids)):
        raise ValueError(f"{path}: duplicate sample ids")
    for s in samples:
        if len(s["source"]) != 1 or next(iter(s["source"])) not in SOURCE_KINDS:
            raise ValueError(f"{s['id']}: source must be one of {SOURCE_KINDS}")
        if not s["formats"] or not set(s["formats"]) <= set(FORMATS):
            raise ValueError(f"{s['id']}: formats must be a non-empty subset of {FORMATS}")
    return samples


def hermetic_env() -> dict[str, str]:
    """Inherited environment without CADPEEK_* / MAIYULAO_* variables."""
    return {k: v for k, v in os.environ.items() if not k.startswith(("CADPEEK_", "MAIYULAO_"))}


def run_cli(cli: str, args: list[str], stdin: str | None = None, timeout: float = 120) -> dict:
    # timeout is a liveness bound: a single call measures < 5 s; this is a liveness check,
    # not a performance assertion.
    process = subprocess.run([cli, *map(str, args)], input=stdin, capture_output=True, text=True,
                             timeout=timeout, env=hermetic_env())
    if process.returncode != 0:
        tail = process.stderr.encode("utf-8")[-STDERR_TAIL_BYTES:].decode("utf-8", "replace")
        raise RuntimeError(f"{args[0]} exited with {process.returncode}: {tail}")
    return json.loads(process.stdout)


def materialize(sample: dict, fmt: str, workdir: Path, cli: str) -> Path:
    workdir.mkdir(parents=True, exist_ok=True)
    # Boundary for the upward .maiyulao-context.toml lookup.
    (workdir / ".git").mkdir(exist_ok=True)
    (kind, rel), = sample["source"].items()
    if kind == "create":
        target = workdir / f"{sample['id']}.{fmt}"
        target.unlink(missing_ok=True)
        run_cli(cli, ["annotate", "--create", common.REPO / rel, "-o", target, "--json"])
        return target
    source = common.REPO / rel
    if source.suffix.lower() != f".{fmt}":
        raise ValueError(f"{sample['id']}: fixture {rel} is not {fmt}")
    target = workdir / f"{sample['id']}{source.suffix}"
    shutil.copy(source, target)
    return target


def _handle_order(handle: str) -> int:
    return int(handle, 16)


def _attribs(entity) -> dict[str, str]:
    return {a.dxf.tag: a.dxf.text for a in entity.attribs}


def _selected(entity, select: dict) -> bool:
    etype = entity.dxftype()
    if "etype" in select and etype != select["etype"]:
        return False
    if "layer" in select and entity.dxf.layer != select["layer"]:
        return False
    if "text" in select and (etype != "TEXT" or entity.dxf.text != select["text"]):
        return False
    if "attrib" in select:
        if etype != "INSERT":
            return False
        values = _attribs(entity)
        return all(values.get(tag) == value for tag, value in select["attrib"].items())
    return True


def select_target(doc, select: dict) -> str:
    """Handle of the single Model entity the selector picks; ValueError unless exactly one."""
    unknown = set(select) - SELECT_KEYS
    if unknown or not select or ("handle" in select and len(select) > 1):
        raise ValueError(f"unsupported selector {select}")
    if "handle" in select:
        matches = [e for e in doc.modelspace() if e.dxf.handle == select["handle"]]
    else:
        matches = sorted((e for e in doc.modelspace() if _selected(e, select)),
                         key=lambda e: _handle_order(e.dxf.handle))
        if "index" in select:
            index = select["index"]
            matches = matches[index:index + 1] if isinstance(index, int) and index >= 0 else []
    if len(matches) != 1:
        raise ValueError(f"selector {select} matched {len(matches)} entities, expected exactly 1")
    return matches[0].dxf.handle


def build_spec(sample: dict, snapshot_version: str, handle: str) -> dict:
    return {
        "snapshot_version": snapshot_version,
        "operations": [{"op": "set", "handle_hex": handle, **sample["set"],
                        "expected_old": sample["expected_old"]}],
        "expected_changes": {"modified": [handle], "added": [], "removed": []},
    }


def _target_value(entity, expect: dict) -> tuple[bool, dict]:
    got = {}
    for key, want in expect.items():
        if key in ("text", "dimension_text"):
            got[key] = entity.dxf.get("text") if entity is not None else None
        elif key == "attrib":
            values = _attribs(entity) if entity is not None and entity.dxftype() == "INSERT" else {}
            got[key] = {tag: values.get(tag) for tag in want}
        else:
            raise ValueError(f"unsupported expect key {key!r}")
    return got == expect, {"expected": expect, "got": got}


def _key_fields(entity) -> dict:
    fields = {"dxftype": entity.dxftype(), "layer": entity.dxf.layer}
    if fields["dxftype"] == "TEXT":
        fields["text"] = entity.dxf.text
    elif fields["dxftype"] == "INSERT":
        fields["name"] = entity.dxf.name
        fields["attribs"] = _attribs(entity)
    return fields


def check(src_doc, out_doc, handle: str, expect: dict) -> list[dict]:
    src = {e.dxf.handle: e for e in src_doc.modelspace()}
    out = {e.dxf.handle: e for e in out_doc.modelspace()}

    ok, detail = _target_value(out.get(handle), expect)
    target_value = {"name": "target_value", "ok": ok and handle in src, "detail": detail}

    added = sorted(out.keys() - src.keys(), key=_handle_order)
    removed = sorted(src.keys() - out.keys(), key=_handle_order)
    handle_set = {"name": "handle_set", "ok": not added and not removed,
                  "detail": {"added": added, "removed": removed}}

    shared = sorted((src.keys() & out.keys()) - {handle}, key=_handle_order)
    changed = []
    for h in shared:
        before, after = _key_fields(src[h]), _key_fields(out[h])
        if before != after:
            changed.append({"handle": h, "fields": sorted(k for k in before.keys() | after.keys()
                                                          if before.get(k) != after.get(k))})
    undeclared = {"name": "undeclared_unchanged", "ok": not changed,
                  "detail": {"compared": len(shared), "changed": len(changed),
                             "examples": changed[:DETAIL_LIMIT]}}

    # audit() may repair out_doc in place, so it runs after every other check.
    audit = out_doc.audit()
    audit_errors = {"name": "audit_errors", "ok": not audit.errors,
                    "detail": {"errors": len(audit.errors), "fixes": len(audit.fixes)}}
    return [target_value, handle_set, undeclared, audit_errors]


def oda_dxf(dwgs: list[Path]) -> list[Path]:
    """DXF conversions of `dwgs` through ODA; RuntimeError if any conversion failed."""
    import oracle_eval  # main() puts scripts/ on sys.path and sets oracle_eval.ODA_BIN

    converted = oracle_eval.oda_convert(dwgs)
    failed = [p.name for p in dwgs if converted.get(p) is None]
    if failed:
        raise RuntimeError(f"ODA File Converter could not convert {', '.join(failed)}")
    return [converted[p] for p in dwgs]


def oda_pair(src: Path, out: Path) -> tuple[Path, Path]:
    src_dxf, out_dxf = oda_dxf([src, out])
    return src_dxf, out_dxf


def _oda_check(exc: RuntimeError) -> dict:
    return {"name": "oda_convert", "ok": False, "detail": str(exc)}


def run_sample(sample: dict, fmt: str, cli: str, workdir: Path) -> dict:
    via_oda = fmt == "dwg"
    basis = ODA_BASIS if via_oda else BASIS
    source = materialize(sample, fmt, workdir, cli)
    try:
        src_dxf = oda_dxf([source])[0] if via_oda else source
    except RuntimeError as exc:
        return {"sample": sample["id"], "format": fmt, "ok": False, "basis": basis, "handle": None,
                "checks": [_oda_check(exc)], "invariants": []}
    src_doc = ezdxf.readfile(src_dxf)
    handle = select_target(src_doc, sample["select"])
    snapshot = run_cli(cli, ["query", source, "--layout", "Model", "--json"])["snapshot_version"]
    spec = build_spec(sample, snapshot, handle)
    output = workdir / f"{sample['id']}.edited.{fmt}"
    output.unlink(missing_ok=True)
    checks = []
    try:
        response = run_cli(cli, ["annotate", source, "--edit", "-", "-o", output, "--json"],
                           stdin=json.dumps(spec, ensure_ascii=False))
    except RuntimeError as exc:
        # A refused edit is an oracle finding: record it and leave the sample failed.
        published = {"name": "edit_published", "ok": False, "detail": str(exc)}
    else:
        closed_world = response.get("closed_world")
        published = {"name": "edit_published",
                     "ok": response.get("published") is True
                     and isinstance(closed_world, dict) and closed_world.get("modified") == [handle],
                     "detail": {"published": response.get("published"), "closed_world": closed_world}}
    if output.is_file() and via_oda:
        try:
            src_dxf, out_dxf = oda_pair(source, output)
        except RuntimeError as exc:
            checks = [_oda_check(exc)]
        else:
            converted = {"name": "oda_convert", "ok": True,
                         "detail": {"source_dxf": src_dxf.name, "output_dxf": out_dxf.name}}
            checks = [converted, *check(ezdxf.readfile(src_dxf), ezdxf.readfile(out_dxf), handle,
                                        sample["expect"])]
    elif output.is_file():
        checks = check(src_doc, ezdxf.readfile(output), handle, sample["expect"])
    ok = published["ok"] and bool(checks) and all(c["ok"] for c in checks)
    return {"sample": sample["id"], "format": fmt, "ok": ok, "basis": basis, "handle": handle,
            "checks": checks, "invariants": [published]}


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--cli", default=None, help="candidate binary (default: common.cad_bin())")
    parser.add_argument("--samples", type=Path, default=SAMPLES)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--only", default=None, help="run a single sample id")
    parser.add_argument("--dwg", action="store_true",
                        help="run the DWG samples through ODA (needs ODA_BIN)")
    args = parser.parse_args(argv)
    fmt, basis = ("dwg", ODA_BASIS) if args.dwg else ("dxf", BASIS)
    if args.dwg:
        oda = Path(os.environ.get("ODA_BIN", ""))
        if not os.environ.get("ODA_BIN") or not oda.is_file():
            print(f"ODA File Converter not found at {oda}; set ODA_BIN", file=sys.stderr)
            return 2
        sys.path.insert(0, str(common.REPO / "scripts"))
        import oracle_eval
        oracle_eval.ODA_BIN = oda
    cli = args.cli or common.cad_bin()
    samples = load_samples(args.samples)
    if args.dwg:
        samples = [s for s in samples if "dwg" in s["formats"]]
    if args.only is not None:
        samples = [s for s in samples if s["id"] == args.only]
        if not samples:
            parser.error(f"unknown sample id {args.only!r}")
    results = []
    with tempfile.TemporaryDirectory(prefix="edit-oracle-") as tmp:
        for sample in samples:
            result = run_sample(sample, fmt, cli, Path(tmp) / sample["id"])
            results.append(result)
            failed = [c["name"] for c in result["checks"] + result["invariants"] if not c["ok"]]
            print(f"{result['sample']:<24} {result['format']}  "
                  f"{'ok' if result['ok'] else 'FAIL ' + ','.join(failed)}")
    passed = sum(r["ok"] for r in results)
    report = {
        "_meta": {"kind": "edit-oracle-report", "basis": basis,
                  "binary_sha16": common.sha16(cli), "samples_sha16": common.sha16(args.samples)},
        "results": results,
        "passed": passed,
        "total": len(results),
    }
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / "report.json").write_text(json.dumps(report, ensure_ascii=False, indent=1) + "\n",
                                          encoding="utf-8")
    print(f"passed {passed}/{len(results)} (basis {basis}) -> {args.out / 'report.json'}")
    return 0 if results and passed == len(results) else 1


if __name__ == "__main__":
    sys.exit(main())
