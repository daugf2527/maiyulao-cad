#!/usr/bin/env python3
"""Attribute net-area divergences to one primary and one sub-class, without changing either result.

Each divergent sample (net relative error above NET_REL_LIMIT against the independent
t5_oracle reference) receives exactly one primary class:

  A reference defect      A1 reference definition, A9 reference error (human labels only)
  B topology / noding     A4 duplicate boundary, A5 hole/island deduction, A8 closure tolerance
  C curve sampling        A3 arc approximation
  D unit / scale / space  A2 unit factor, A6 block or xref transform (human label only)
  E source ambiguity      A7 layer definition
  F unattributed          no rule matched; the reason carries the evidence summary

Rules are an ordered, deterministic reading of existing diagnostics (t5_oracle,
area_divergence.diagnose); the first match wins, so a secondary mechanism may be hidden.
The report lists attributions only. It is not a quality rate and must not be scaled to one.

Corpora:
  synthetic  tests/fixtures/torture_master.dxf, examples/*.json created with `annotate --create`,
             and the five analytic cases of t5_quantities_eval (default)
  public     tests/fixtures/public_dwgs/*.dwg against .oracle_eval/dxf/<sha16>.dxf. Build that cache
             first with `python scripts/oracle_eval.py run tests/fixtures/public_dwgs --name <name>`
             (needs the ODA converter); without the cache the public part is skipped.

Reports stay local (default .oracle_eval/area_attribution/<corpus>.json, gitignored).

Usage:
  uv run --no-project --with shapely --with ezdxf python scripts/eval/area_attribution_report.py
  ... --corpus public --labels labels.json
  ... --corpus synthetic --case <case_id>      # replay one case and print its evidence
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile

import ezdxf

import common
from saferun import safe_run
import t5_oracle
import area_divergence
from t5_quantities_eval import _rel_err, eval_analytic_closed_form

PRIMARY = ("A", "B", "C", "D", "E", "F")
SUB_TO_PRIMARY = {"A1": "A", "A9": "A", "A4": "B", "A5": "B", "A8": "B",
                  "A3": "C", "A2": "D", "A6": "D", "A7": "E"}
HUMAN_ONLY = {"A1", "A6", "A9"}
# Same limit as the real-drawing net comparison in t5_quantities_eval.
NET_REL_LIMIT = 1e-4
UNIT_FACTORS = (10, 100, 1000, 25.4, 304.8, 12)
UNIT_TOLERANCE = 1e-6
ANALYTIC_NOTE = "analytic case without diagnostic replay"
MISSING_CACHE = "missing .oracle_eval/dxf"
SCRIPT = Path(__file__).resolve()


class Incomparable(Exception):
    """The independent reference or the diagnostic replay is unavailable."""


def _known(ev, *keys):
    return all(ev.get(k) is not None for k in keys)


def _label(label):
    primary, sub, reason = label.get("primary"), label.get("sub"), label.get("reason")
    expected = SUB_TO_PRIMARY.get(sub) if sub is not None else "F"
    if expected is None or primary != expected:
        raise ValueError(f"label sub {sub!r} does not map to primary {primary!r}")
    if not isinstance(reason, str) or not reason:
        raise ValueError("label needs a reason")
    return dict(primary=primary, sub=sub, rule="human_label", reason=reason)


def classify(ev: dict, label: dict | None = None) -> dict:
    """First matching rule wins. The primary class always follows SUB_TO_PRIMARY."""
    if label is not None:
        return _label(label)

    def hit(sub, rule, reason):
        return dict(primary=SUB_TO_PRIMARY[sub], sub=sub, rule=rule, reason=reason)

    if _known(ev, "measured", "reference") and ev["measured"] > 0 and ev["reference"] > 0:
        ratio = ev["measured"] / ev["reference"]
        for k in UNIT_FACTORS:
            for value in (ratio, 1 / ratio):
                if _rel_err(value, k * k) <= UNIT_TOLERANCE:
                    return hit("A2", "unit_scale", f"measured/reference ratio {ratio!r} "
                               f"matches unit factor {k}^2")
    if (_known(ev, "measured", "nonplot_reference")
            and _rel_err(ev["measured"], ev["nonplot_reference"]) <= NET_REL_LIMIT):
        return hit("A7", "nonplot_layer", "measured net matches the reference that "
                   "includes non-plotting layers")
    if ev.get("coverage_count"):
        return hit("A8", "closure_coverage", f"{ev['coverage_count']} ring pairs covered only "
                   "within one grid step")
    if _known(ev, "loops", "rings") and ev["loops"] != ev["rings"]:
        return hit("A4", "duplicate_boundary", f"exported loops {ev['loops']} differ from "
                   f"reference rings {ev['rings']}")
    if (_known(ev, "measured", "reference", "gross_measured", "gross_reference")
            and _rel_err(ev["gross_measured"], ev["gross_reference"]) <= NET_REL_LIMIT
            and _rel_err(ev["measured"], ev["reference"]) > NET_REL_LIMIT):
        return hit("A5", "hole_island", "gross area agrees while net area diverges")
    if _known(ev, "sagitta_spread") and ev["sagitta_spread"] > NET_REL_LIMIT:
        return hit("A3", "curve_sampling", f"reference net varies by {ev['sagitta_spread']!r} "
                   "across sagittas")
    summary = json.dumps(ev, sort_keys=True, allow_nan=False)
    return dict(primary="F", sub=None, rule="unmatched", reason="no rule matched: " + summary)


def _child_env():
    return {k: v for k, v in os.environ.items() if not k.startswith(("CADPEEK_", "MAIYULAO_"))}


def _measure(cli, path, *extra):
    result = safe_run([cli, "measure", str(path), *extra, "--layout", "Model", "--no-rotate",
                       "--json"], timeout=150, env=_child_env())
    if result["rc"] != 0:
        raise Incomparable(f"measure failed rc={result['rc']}: {result['err'][-200:]}")
    value = json.loads(result["out"])
    if not common.valid_payload("measure", value):
        raise Incomparable("invalid measure result")
    return value


def _sagitta_spread(samples):
    by_grid = {}
    for sample in samples:
        by_grid.setdefault(sample["grid"], []).append(sample["net"])
    return max((_rel_err(max(v), min(v)) for v in by_grid.values()), default=None)


def evidence_for_dxf(path: Path, cli: str, *, measured: Path | None = None) -> dict:
    """Measure `measured` (default `path`) with the CLI; replay the reference on the DXF `path`."""
    target = measured or path
    try:
        m = _measure(cli, target)
        loops = _measure(cli, target, "--loops", "--limit", "0")
        doc = ezdxf.readfile(path)
        ref = t5_oracle.drawing_reference(doc, target)
        if ref["net"] is None:
            raise Incomparable(ref.get("reason") or "reference_unavailable")
        paths = list(t5_oracle.visible_paths(doc, strict=True, area_only=True, drawing=target,
                                             sagitta=1e-5))
        diag = area_divergence.diagnose(paths, loops)
        nonplot = t5_oracle._planar_net(list(t5_oracle.visible_paths(
            doc, include_nonplot=True, strict=True, area_only=True, drawing=target,
            sagitta=1e-5)), 1e-7)["net"]
        return dict(measured=common.quantity(m, "total_net_area"), reference=ref["net"],
                    gross_measured=m.get("total_gross_area"), gross_reference=ref["gross"],
                    nonplot_reference=nonplot, coverage_count=len(diag["coverage"]),
                    loops=diag["loops"], rings=diag["rings"],
                    sagitta_spread=_sagitta_spread(ref["samples"]))
    except t5_oracle.IncompleteReference as exc:
        raise Incomparable(str(exc)) from exc
    except ValueError as exc:
        raise Incomparable(f"{type(exc).__name__}: {exc}") from exc


def _case_id(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()[:12]


def _replay(compared, incomparable, case_id, source, dxf, cli, measured=None):
    try:
        compared.append((case_id, source, evidence_for_dxf(dxf, cli, measured=measured)))
    except Incomparable as exc:
        incomparable.append(dict(case_id=case_id, reason=str(exc)))


def collect_synthetic(cli, only=None):
    compared, incomparable = [], []
    sources = [common.REPO / "tests" / "fixtures" / "torture_master.dxf",
               *sorted((common.REPO / "examples").glob("*.json"))]
    with tempfile.TemporaryDirectory(prefix="area-attribution-") as tmp:
        for source in sources:
            case_id = _case_id(source)
            if only is not None and case_id != only:
                continue
            dxf = source
            if source.suffix == ".json":
                dxf = Path(tmp) / f"{case_id}.dxf"
                result = safe_run([cli, "annotate", "--create", str(source), "--out", str(dxf)],
                                  timeout=150, env=_child_env())
                if result["rc"] != 0:
                    incomparable.append(dict(case_id=case_id, reason="create failed rc="
                                             f"{result['rc']}: {result['err'][-200:]}"))
                    continue
            _replay(compared, incomparable, case_id, "synthetic", dxf, cli)
    analytic = 0
    if only is None or only.startswith("analytic:"):
        rows = eval_analytic_closed_form(cli)["cases"]
        analytic = len(rows)
        for row in rows:
            case_id = "analytic:" + row["case"]
            if only is None or case_id == only:
                compared.append((case_id, "analytic", dict(rel_err=row["net_rel_err"],
                                                           note=ANALYTIC_NOTE)))
    files = sum(1 for c in compared if c[1] == "synthetic")
    summary = dict(files=len(sources), analytic_cases=analytic, compared=files)
    return summary, compared, incomparable


def collect_public(cli, only=None):
    if not common.DXF_CACHE.is_dir():
        return dict(skipped=MISSING_CACHE), [], []
    compared, incomparable = [], []
    drawings = common.dataset("public")
    for dwg in drawings:
        case_id = _case_id(dwg)
        if only is not None and case_id != only:
            continue
        dxf = common.dxf_for(dwg)
        if not dxf.is_file():
            incomparable.append(dict(case_id=case_id, reason="missing_reference"))
            continue
        _replay(compared, incomparable, case_id, "public", dxf, cli, measured=Path(dwg))
    return dict(files=len(drawings), compared=len(compared)), compared, incomparable


def build_report(meta, corpus, compared, incomparable, labels):
    """Pure: keep divergent cases only and attribute each one exactly once."""
    cases = []
    for case_id, source, ev in compared:
        rel_err = ev["rel_err"] if "rel_err" in ev else _rel_err(ev["measured"], ev["reference"])
        if rel_err <= NET_REL_LIMIT:
            continue
        corpus_name = "public" if source == "public" else "synthetic"
        cases.append(dict(
            case_id=case_id, source=source, **classify(ev, labels.get(case_id)),
            evidence_ref=("python scripts/eval/area_attribution_report.py "
                          f"--corpus {corpus_name} --case {case_id}"),
            measured=ev.get("measured"), reference=ev.get("reference"), rel_err=rel_err))
    cases.sort(key=lambda c: (c["source"], c["case_id"]))
    by_primary = dict.fromkeys(PRIMARY, 0)
    by_sub = dict.fromkeys(sorted(SUB_TO_PRIMARY), 0)
    for case in cases:
        by_primary[case["primary"]] += 1
        if case["sub"] is not None:
            by_sub[case["sub"]] += 1
    seen = {case["case_id"] for case in cases}
    return {
        "_meta": dict(kind="area-attribution-report", schema="area-attribution/1.0", **meta,
                      net_rel_limit=NET_REL_LIMIT, human_only_subs=sorted(HUMAN_ONLY),
                      unmatched_labels=sorted(set(labels) - seen)),
        "corpus": corpus,
        "cases": cases,
        "incomparable": sorted(incomparable, key=lambda c: c["case_id"]),
        "counts_by_primary": by_primary,
        "counts_by_sub": by_sub,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--cli", help="candidate binary (default: common.cad_bin())")
    parser.add_argument("--corpus", choices=("synthetic", "public", "all"), default="synthetic")
    parser.add_argument("--out", type=Path, help="default .oracle_eval/area_attribution/<corpus>.json")
    parser.add_argument("--labels", type=Path, help="JSON {case_id: {primary, sub, reason}}")
    parser.add_argument("--case", help="replay one case_id and print its evidence")
    args = parser.parse_args()
    cli = str(Path(args.cli or common.cad_bin()).resolve())
    # The reused analytic gate spawns the CLI with the inherited environment.
    for key in [k for k in os.environ if k.startswith(("CADPEEK_", "MAIYULAO_"))]:
        del os.environ[key]
    labels = json.loads(args.labels.read_text(encoding="utf-8")) if args.labels else {}
    for label in labels.values():
        _label(label)

    corpus, compared, incomparable = {}, [], []
    collectors = dict(synthetic=collect_synthetic, public=collect_public)
    for name, collect in collectors.items():
        if args.corpus in (name, "all"):
            corpus[name], rows, missing = collect(cli, args.case)
            compared += rows
            incomparable += missing

    if args.case is not None:
        found = [dict(case_id=c, source=s, evidence=ev, classification=classify(ev, labels.get(c)))
                 for c, s, ev in compared] + incomparable
        if not found:
            parser.error(f"case {args.case} not found in corpus {args.corpus}")
        print(json.dumps(found, indent=2, allow_nan=False))
        return

    meta = dict(binary_sha16=common.sha16(cli), script_sha16=common.sha16(SCRIPT))
    report = build_report(meta, corpus, compared, incomparable, labels)
    out = args.out or common.OUT / "area_attribution" / f"{args.corpus}.json"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(report, indent=2, allow_nan=False) + "\n", encoding="utf-8")
    print(json.dumps(dict(out=str(out), cases=len(report["cases"]),
                          incomparable=len(report["incomparable"]),
                          counts_by_primary=report["counts_by_primary"])))


if __name__ == "__main__":
    sys.exit(main())
