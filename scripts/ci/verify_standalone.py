"""Run the copied CLI on repository-owned drawings. Network isolation is external."""
import argparse
import json
import math
import os
import platform
import shutil
import subprocess
import tempfile
from pathlib import Path

FIXTURES = Path(__file__).resolve().parents[2] / "tests" / "fixtures"
CIRCLE = FIXTURES / "synthetic_refactor" / "circle.dxf"
PARITY = FIXTURES / "synthetic_parity_ac1032.dwg"
VERBS = {"inspect", "query", "measure", "render", "audit", "diff", "annotate"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def check_drawing(run, work, source, bounds, area, circles):
    name = source.name
    shutil.copyfile(source, work / name)
    info = run("inspect", name)
    box = [info["bbox"][k] for k in ("xmin", "ymin", "xmax", "ymax")]
    require(box == bounds, f"{name} inspect bbox {box}")
    query = run("query", name, "--type", "CIRCLE")
    instances = [(row["handle_hex"], tuple(row.get("insert_handle_path") or ()))
                 for row in query["entities"]]
    require(not query["truncated"] and query["total"] == len(circles)
            and sorted(instances) == circles,
            f"{name} circle origins {instances}")
    errors = {}
    measured = None
    evidence = None
    for verb in ("measure", "loops", "audit"):
        data = run(verb, name)
        value = data["total_net_area_cad" if verb == "audit" else "total_net_area"]
        require(not data["loops_incomplete"] and data["area_certainty"] == "exact",
                f"{name} {verb} incomplete or approximate")
        require(math.isclose(value, area, rel_tol=1e-9),
                f"{name} {verb} net area {value}, expected {area}")
        current = data["net_area_error"]
        raw = current["before_output_rounding"]
        require(math.isclose(raw, area, rel_tol=1e-9)
                and current["absolute_output_rounding"] == abs(raw - value)
                and current["bound_unavailable_reason"] == "placement_and_arithmetic_error_not_verified",
                f"{name} {verb} inconsistent rounding evidence {current}")
        if measured is None:
            measured = value
            evidence = current
            for only, key in (("blocks", "total_inserts"), ("lengths", "total_linear_length")):
                projection = run("measure", name, "--only", only)
                require(projection["only"] == only and projection[key] == data[key]
                        and "total_net_area" not in projection,
                        f"{name} {only} projection disagrees with full measurement")
        require(current == evidence, f"{name} {verb} rounding evidence differs from measure")
        require(measured == value, f"{name} {verb} area {value} differs from measure {measured}")
        errors[verb] = abs(value - area)
    png = source.stem + ".png"
    render = run("render", name, "-o", png, "--max-px", "256")
    if source == PARITY:
        render_reasons = [r for r in render.get("degraded_reasons", [])
                          if not r.startswith("missing_font_glyphs(")]
        require(render_reasons == info.get("degraded_reasons", []),
                f"{name} render warnings differ from inspect")
    require(render["bbox"] == bounds and render["drawn_primitives"] > 0,
            f"{name} render extents or primitives")
    require((work / png).read_bytes().startswith(b"\x89PNG\r\n\x1a\n"),
            f"{name} missing PNG signature")
    return {"file": name, "absolute_area_error": errors, "net_area_error": evidence, "circles": len(instances),
            "inspect_warnings": info.get("degraded_reasons", [])}


def verify(binary, work):
    exe = work / ("maiyulao-cad.exe" if os.name == "nt" else "maiyulao-cad")
    shutil.copy(binary, exe)
    env = {k: str(work) for k in ("HOME", "USERPROFILE", "TMP", "TEMP", "TMPDIR")}
    env["PATH"] = ""
    if os.name == "nt":
        env["SystemRoot"] = os.environ["SystemRoot"]

    def run(*args):
        proc = subprocess.run([str(exe), *args, "--json"], check=False, cwd=work, env=env,
                              stdin=subprocess.DEVNULL, capture_output=True, timeout=30)
        require(proc.returncode == 0, f"{args} exit {proc.returncode}: {proc.stderr[-512:]!r}")
        try:
            result = json.loads(proc.stdout)
            if args[0] == "inspect":
                result = result["inspect"]
            require(result["ok"] is True, "command failed")
            if result.get("degraded"):
                reasons = result.get("degraded_reasons")
                # The parity DWG references txt.shx and contains CJK text. Beyond the
                # missing SHX file itself, render may honestly report uncovered glyphs
                # (missing_font_glyphs) when the host has no CJK-capable font — that is
                # environment-dependent (bare Linux vs Windows/macOS runners) and correct.
                if args[:2] not in (("inspect", PARITY.name), ("render", PARITY.name)):
                    require(False, f"degraded: {reasons}")
                font_glyph_reasons = [r for r in reasons if r.startswith("missing_font_glyphs(")]
                rest = [r for r in reasons if not r.startswith("missing_font_glyphs(")]
                require(rest == ["missing_shx_fonts(1)"]
                        and (not font_glyph_reasons or args[0] == "render")
                        and (args[0] == "render" or result["missing_shx_fonts"] == ["txt"]),
                        f"degraded: {reasons}")
        except (ValueError, KeyError, TypeError) as exc:
            raise ValueError(f"{args}: {exc}") from exc
        return result

    version = run("--version")
    doctor = run("doctor")
    schema = run("schema")
    require(doctor["runtime"] == "pure-rust-standalone" and
            doctor["python_required"] is False and doctor["oda_required"] is False,
            "standalone runtime required")
    require(version["version"] == doctor["version"] == schema["version"] and
            version["build_id"] == doctor["build_id"], "inconsistent build identity")
    require(VERBS <= {entry["name"] for entry in schema["commands"]}, "missing core verbs")

    # The DWG has an 80 x 40 rectangle, two r=10 holes and two r=2 block instances.
    drawings = [
        check_drawing(run, work, CIRCLE, [-100, -100, 100, 100], 10000 * math.pi,
                      [("20", ())]),
        check_drawing(run, work, PARITY, [0, 0, 80, 65], 3200 - 208 * math.pi,
                      [("33", ()), ("34", ()), ("39", ("3A",)), ("39", ("3C",))]),
    ]
    # Verify a copied binary with no interpreter or external tools on PATH.
    log = work / "private trace.jsonl"
    env["MAIYULAO_TRACE_JSONL"] = str(log)
    index = run("query", PARITY.name, "--origin-index")
    circles = [row for row in index["instances"] if row["handle"] == "39"]
    require(len(circles) == 2 and circles[0]["instance"] != circles[1]["instance"],
            "the two block placements must have distinct IDs")
    selected = "instance:" + circles[0]["instance"]
    measured = run("measure", PARITY.name, "--source", selected)
    require(measured["entity"]["insert_handle_path"] == circles[0]["insert_handle_path"],
            "measurement resolved a different placement")
    before = log.read_bytes()
    playback = run("doctor", "--replay", str(log), "--source", selected)
    stages = [e["data"]["stage"] for e in playback["events"]]
    require(before == log.read_bytes() and playback["complete"] and
            stages == ["query.placement", "measure.source"], "invalid trace replay")
    del env["MAIYULAO_TRACE_JSONL"]
    plan = FIXTURES.parents[1] / "examples" / "apartment.json"
    shutil.copyfile(plan, work / plan.name)
    for ext in ("dwg", "dxf"):
        output = f"apartment.{ext}"
        created = run("annotate", "--create", plan.name, "-o", output)
        require(created["readback_verified"] and created["blocks_created"] == 3,
                f"{output} drawing creation or readback failed")
        area = run("measure", output, "--layer", "AREA", "--loops")
        require(area["total_net_area_m2"] == 72 and area["area_m2_confidence"] == "verified",
                f"{output} expected a verified 72 m² outline")
    note = run("annotate", CIRCLE.name, "-o", "review.dxf", "--note", "5,5,check")
    require(note["annotations_added"] == 1 and
            (work / CIRCLE.name).read_bytes() == CIRCLE.read_bytes(), "annotation changed input")
    diff = run("diff", CIRCLE.name, "review.dxf")
    require(diff["unchanged"] == 1 and diff["removed"] == diff["modified"] == 0 and
            diff["added"] == len(diff["changes"]) > 0 and
            all(change["layer"] == note["layer"] for change in diff["changes"]),
            "expected only additions on the review layer")
    return {"ok": True, "host": platform.system(), "machine": platform.machine(),
            "trace_stages": stages, "build_id": version["build_id"], "drawings": drawings, "added": diff["added"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="cad smoke ") as tmp:
            result = verify(args.binary, Path(tmp).resolve())
    except (OSError, ValueError, KeyError, TypeError, subprocess.TimeoutExpired) as exc:
        print(json.dumps({"ok": False, "error": str(exc)}))
        return 1
    print(json.dumps(result))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
