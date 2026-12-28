#!/usr/bin/env python3
"""CI gate enforcing Autodesk DXF/DWG spec compliance (`audit --spec`).

Two modes combined in one deterministic pass:
1. Generated artifacts (hard gate): synthesizes AC1032 and AC1021 DWG/DXF files
   via `eval` (JS facade covering modern entities, TrueColor, transparency,
   2-color gradients, splines, ellipses, dims, tables, wipeouts) and
   `annotate --create examples/apartment.json`, then asserts `error_count == 0`.
2. Optional public corpus scan (`--corpus-dir`): runs `audit --spec --json`
   across deterministic corpus drawings and writes a JSON summary report.
   When `--baseline` is provided, fails if total errors or any file's error
   count increases above the baseline ledger (ratchet, never regresses).
"""
from __future__ import annotations

import argparse
import collections
import json
import re
import subprocess
import sys
import tempfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SUPPORTED_EXTS = {".dwg", ".dxf"}


def _js_showcase(version: str, out_name: str, include_transparency: bool = True) -> str:
    layer_tr = ", transparency: 25" if include_transparency else ""
    line_tr = ", transparency: 30" if include_transparency else ""
    return f"""
const d = new cad.Drawing({{ units: "mm", version: "{version}", dimension_height: 120 }});
d.layer("GEOM", {{ color: 7, rgb: [20, 120, 220]{layer_tr} }});
d.layer("GRAD", {{ color: 3 }});
d.layer("ANNO", {{ color: 2 }});
d.linetype("DASHED_SPEC", [6, -3], {{ description: "Spec dashed" }});
d.dimStyle("BASE_SPEC", {{ text_height: 100, arrow_size: 80, decimals: 0 }});
d.dimStyle("CHILD_SPEC", {{ based_on: "BASE_SPEC", text_gap: 25 }});
d.rect(0, 0, 4000, 3000, {{ layer: "GEOM", linetype: "DASHED_SPEC" }});
d.line([0, 0], [4000, 3000], {{ layer: "GEOM", color: {{ rgb: [255, 80, 0] }}{line_tr} }});
d.circle(1000, 1000, 300, {{ layer: "GEOM" }});
d.arc(2000, 1000, 400, 0, 180, {{ layer: "GEOM" }});
d.ellipse([3000, 1000], 260, 160, {{ layer: "GEOM" }});
d.ellipse([3000, 1800], [260, 0], 0.65, {{ layer: "GEOM" }});
d.spline([[0, 3500], [1000, 4000], [2000, 3200], [3000, 3900]], {{ layer: "GEOM" }});
d.hatch(
  [[0, 0], [1200, 0], [1200, 900], [0, 900]],
  {{
    layer: "GRAD",
    gradient: {{
      name: "LINEAR",
      angle_deg: 45,
      shift: 0.5,
      colors: [
        {{ pos: 0, rgb: [255, 200, 0] }},
        {{ pos: 1, rgb: [200, 30, 30] }},
      ],
    }},
  }}
);
d.text([100, 3100], "DXF SPEC GATE", {{ layer: "ANNO", height: 120, justify: "center" }});
d.mtext([100, 2700], "Line one\\nLine two", {{ layer: "ANNO", height: 100, width: 1200 }});
d.linearDim([0, 0], [4000, 0], {{ layer: "ANNO", offset: -400, style: "CHILD_SPEC" }});
d.leader([[1000, 1000], [1400, 1400]], {{ layer: "ANNO" }});
d.wipeout([[500, 500], [700, 500], [700, 700], [500, 700]], {{ layer: "GEOM" }});
d.table([4500, 3000], [["A", "B"], ["1", "2"]], {{ layer: "ANNO", row_height: 200, column_width: 500 }});
return d.save("{out_name}");
"""


def _run_cmd(cmd: list[str], cwd: Path | None = None, timeout: int = 120) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )


def _audit_spec(bin_path: str, drawing: Path) -> dict:
    proc = _run_cmd([bin_path, "audit", str(drawing), "--spec", "--json"])
    if proc.returncode != 0:
        raise RuntimeError(f"audit failed ({proc.returncode}) on {drawing}: {proc.stderr.strip()}")
    payload = json.loads(proc.stdout)
    if "spec_audit" not in payload:
        raise RuntimeError(f"missing spec_audit in output for {drawing}")
    return payload["spec_audit"]


def _check_generated(bin_path: str) -> tuple[list[dict], int]:
    failures = 0
    results: list[dict] = []
    with tempfile.TemporaryDirectory(prefix="dxf_spec_gate_") as td:
        ws = Path(td)
        (ws / ".git").mkdir()
        cases: list[tuple[str, list[str], Path]] = []
        for version, ext, use_tr in [
            ("AC1032", "dwg", True),
            ("AC1032", "dxf", True),
            ("AC1024", "dwg", True),
            ("AC1021", "dwg", False),
            ("AC1021", "dxf", False),
        ]:
            out_name = f"showcase_{version}.{ext}"
            script = ws / f"showcase_{version}_{ext}.js"
            script.write_text(_js_showcase(version, out_name, use_tr), encoding="utf-8")
            cases.append((
                out_name,
                [bin_path, "eval", "--workspace", str(ws), "--file", str(script), "--json"],
                ws / out_name,
            ))
        apt_json = REPO_ROOT / "examples" / "apartment.json"
        if apt_json.is_file():
            apt_dwg = ws / "apartment.dwg"
            cases.append((
                "examples_apartment.dwg",
                [bin_path, "annotate", "--create", str(apt_json), "-o", str(apt_dwg), "--json"],
                apt_dwg,
            ))

        for label, cmd, out_path in cases:
            gen = _run_cmd(cmd, cwd=ws)
            if gen.returncode != 0 or not out_path.is_file():
                failures += 1
                results.append({"name": label, "status": "generate_failed", "stderr": gen.stderr.strip()})
                continue
            sa = _audit_spec(bin_path, out_path)
            ok = sa["error_count"] == 0
            if not ok:
                failures += 1
            results.append({
                "name": label,
                "status": "ok" if ok else "spec_error",
                "error_count": sa["error_count"],
                "warning_count": sa["warning_count"],
                "by_code": dict(collections.Counter(f["code"] for f in sa["findings"])),
            })

        # Decompile -> replay AC1032 showcase must preserve spec compliance (`error_count == 0`).
        replay_name = "replayed_AC1032.dwg"
        replay_script = ws / "replay_ac1032.js"
        replay_script.write_text(
            """
const doc = cad.open("showcase_AC1032.dwg", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return { code: dec.code };
""",
            encoding="utf-8",
        )
        r_dec = _run_cmd([bin_path, "eval", "--workspace", str(ws), "--file", str(replay_script), "--json"], cwd=ws)
        if r_dec.returncode != 0:
            failures += 1
            results.append({"name": replay_name, "status": "decompile_failed", "stderr": r_dec.stderr.strip()})
        else:
            payload = json.loads(r_dec.stdout)["result"]
            js_file = ws / f"{replay_name}.js"
            js_file.write_text(f'{payload["code"]}\nreturn d.save("{replay_name}");\n', encoding="utf-8")
            sub_gen = _run_cmd([bin_path, "eval", "--workspace", str(ws), "--file", str(js_file), "--json"], cwd=ws)
            sub_out = ws / replay_name
            if sub_gen.returncode != 0 or not sub_out.is_file():
                failures += 1
                results.append({"name": replay_name, "status": "replay_failed", "stderr": sub_gen.stderr.strip()})
            else:
                sa = _audit_spec(bin_path, sub_out)
                ok = sa["error_count"] == 0
                if not ok:
                    failures += 1
                results.append({"name": replay_name, "status": "ok" if ok else "spec_error", "error_count": sa["error_count"], "warning_count": sa["warning_count"], "by_code": dict(collections.Counter(f["code"] for f in sa["findings"]))})

        # Negative control 1: compiler refuses explicit transparency (440) when targeting AC1021.
        neg_name = "neg_AC1021_transparency.dwg"
        neg_script = ws / "neg_ac1021_tr.js"
        neg_script.write_text(_js_showcase("AC1021", neg_name, True), encoding="utf-8")
        neg_gen = _run_cmd([bin_path, "eval", "--workspace", str(ws), "--file", str(neg_script), "--json"], cwd=ws)
        refused_cleanly = neg_gen.returncode != 0 and "AC1024" in (neg_gen.stdout + neg_gen.stderr)
        if not refused_cleanly:
            failures += 1
        results.append({
            "name": f"{neg_name}_compiler_guard",
            "status": "expected_refusal_caught" if refused_cleanly else "missed_compiler_guard",
        })

        # Negative control 2: audit --spec still catches DXF 440 transparency in pre-AC1024 files.
        ac21_dxf = ws / "showcase_AC1021.dxf"
        if ac21_dxf.is_file():
            raw_dxf = ac21_dxf.read_bytes().decode("utf-8")
            eol = "\r\n" if "\r\n" in raw_dxf else "\n"
            patched_dxf, n_sub = re.subn(
                r"(100\r?\nAcDbLine\r?\n)",
                f"440{eol}33554496{eol}\\1",
                raw_dxf,
                count=1,
            )
            if n_sub != 1:
                failures += 1
                results.append({"name": "neg_AC1021_injected.dxf", "status": "patch_marker_not_found"})
            else:
                injected_dxf = ws / "neg_AC1021_injected.dxf"
                injected_dxf.write_bytes(patched_dxf.encode("utf-8"))
                sa = _audit_spec(bin_path, injected_dxf)
                codes = collections.Counter(f["code"] for f in sa["findings"])
                ok = codes.get("version_unsupported_transparency", 0) > 0
                if not ok:
                    failures += 1
                results.append({
                    "name": injected_dxf.name,
                    "status": "expected_violation_caught" if ok else "missed_expected_violation",
                    "error_count": sa["error_count"],
                    "warning_count": sa["warning_count"],
                    "by_code": dict(codes),
                })
    return results, failures


def _scan_corpus(bin_path: str, corpus_dir: Path, max_files: int) -> dict:
    files = sorted(
        p for p in corpus_dir.rglob("*")
        if p.is_file() and p.suffix.lower() in SUPPORTED_EXTS
    )[:max_files]
    total_errors = 0
    total_warnings = 0
    by_code: collections.Counter[str] = collections.Counter()
    by_file: dict[str, dict] = {}
    skipped: list[dict] = []

    for path in files:
        rel = str(path.relative_to(corpus_dir))
        try:
            sa = _audit_spec(bin_path, path)
        except Exception as exc:  # noqa: BLE001 — record unreadable corpus file honestly
            skipped.append({"file": rel, "error": str(exc)})
            continue
        total_errors += sa["error_count"]
        total_warnings += sa["warning_count"]
        file_codes = collections.Counter(f["code"] for f in sa["findings"])
        by_code.update(file_codes)
        by_file[rel] = {
            "error_count": sa["error_count"],
            "warning_count": sa["warning_count"],
            "by_code": dict(file_codes),
        }

    return {
        "scanned": len(by_file),
        "skipped": skipped,
        "total_errors": total_errors,
        "total_warnings": total_warnings,
        "by_code": dict(by_code),
        "by_file": by_file,
    }


def _check_baseline(corpus_report: dict, baseline_path: Path) -> list[str]:
    base = json.loads(baseline_path.read_text(encoding="utf-8"))
    regressions: list[str] = []
    if corpus_report["total_errors"] > base.get("total_errors", 0):
        regressions.append(
            f"total_errors regressed: {corpus_report['total_errors']} > {base.get('total_errors', 0)}"
        )
    base_files = base.get("by_file", {})
    for rel, entry in corpus_report["by_file"].items():
        if rel in base_files and entry["error_count"] > base_files[rel].get("error_count", 0):
            regressions.append(
                f"{rel}: error_count regressed {entry['error_count']} > {base_files[rel]['error_count']}"
            )
    return regressions


def main() -> int:
    parser = argparse.ArgumentParser(description="Autodesk DXF/DWG spec compliance CI gate")
    parser.add_argument("bin", help="Path to maiyulao-cad CLI binary")
    parser.add_argument("--corpus-dir", type=Path, help="Optional public corpus directory to audit")
    parser.add_argument("--max-corpus", type=int, default=30, help="Max corpus drawings to scan")
    parser.add_argument("--baseline", type=Path, help="Optional JSON baseline ledger for corpus ratchet")
    parser.add_argument("--out", type=Path, help="Optional path to write JSON report")
    args = parser.parse_args()

    bin_abs = str(Path(args.bin).resolve())
    gen_results, gen_failures = _check_generated(bin_abs)
    report: dict = {"generated": gen_results, "generated_failures": gen_failures}
    print(f"[dxf-spec-gate] generated: {len(gen_results)} cases, {gen_failures} failures")
    for item in gen_results:
        print(f"  - {item['name']}: {item['status']} errors={item.get('error_count', '?')} warnings={item.get('warning_count', '?')} codes={item.get('by_code', item.get('stderr', ''))}")

    regressions: list[str] = []
    if args.corpus_dir and args.corpus_dir.is_dir():
        corpus_report = _scan_corpus(bin_abs, args.corpus_dir, args.max_corpus)
        report["corpus"] = corpus_report
        print(
            f"[dxf-spec-gate] corpus: scanned={corpus_report['scanned']} "
            f"skipped={len(corpus_report['skipped'])} "
            f"errors={corpus_report['total_errors']} warnings={corpus_report['total_warnings']} "
            f"by_code={corpus_report['by_code']}"
        )
        if args.baseline and args.baseline.is_file():
            regressions = _check_baseline(corpus_report, args.baseline)
            report["corpus_regressions"] = regressions
            for msg in regressions:
                print(f"  [REGRESSION] {msg}")

    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    return 1 if (gen_failures > 0 or regressions) else 0


if __name__ == "__main__":
    sys.exit(main())
