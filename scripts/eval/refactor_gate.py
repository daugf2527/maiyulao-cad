"""Run synthetic geometry, PDF, catalog and warm-cache contracts against an explicit CLI.

Every selected case must run and pass. Missing dependencies and crashes fail the gate.
"""

import argparse
import json
import math
import os
import shutil
import queue
import threading
import subprocess
import sys
import tempfile
from pathlib import Path

CASE_IDS = {"G00", *(f"G{i:02d}" for i in range(1, 10)), "P01", "D01", "X01"}


parser = argparse.ArgumentParser()
parser.add_argument("binary", type=Path)
parser.add_argument("--case", choices=sorted(CASE_IDS), action="append")
parser.add_argument(
    "--group", choices=["geometry", "output", "cache", "all"], default="all"
)
args = parser.parse_args()
B = args.binary.resolve()
C = Path(__file__).resolve().parents[2] / "tests" / "fixtures" / "synthetic_refactor"
work = tempfile.TemporaryDirectory(prefix="cad-refactor-")
W = Path(work.name)
results = []


def call(op, name, *extra):
    file = C / (name + ".dxf") if isinstance(name, str) else name
    cp = subprocess.run(
        [B, op, file, *extra, "--json"],
        capture_output=True,
        timeout=30,
        cwd=W,
        check=True,
    )
    out = json.loads(cp.stdout)
    if out.get("ok") is False:
        raise RuntimeError("operation failed")
    return out


def check(group, key, fn):
    if args.group not in (group, "all") or (args.case and key not in args.case):
        return
    try:
        passed, actual = fn()
        results.append(dict(id=key, passed=bool(passed), actual=actual))
    except Exception as e:
        results.append(dict(id=key, passed=False, error=f"{type(e).__name__}: {e}"))


def close(x, y):
    return math.isclose(x, y, rel_tol=1e-6, abs_tol=1e-8)


def value(op, name, field, target, *extra):
    val = call(op, name, *extra)[field]
    return close(val, target), val


def spline():
    length = call("measure", "spike")["total_linear_length"]
    peak = call("query", "spike")["entities"][0]["bbox"][3]
    return close(length, 18 + math.sqrt(10001) + math.asinh(100) / 100) and close(
        peak, 50
    ), [length, peak]


def diff(a, b, changed):
    v = call("diff", a, C / (b + ".dxf"))
    got = [v["modified"], v["unchanged"]]
    return got == [int(changed), int(not changed)] and not v.get("degraded"), got


def ellipse():
    area = [
        call("measure", "tilt")["total_net_area"],
        call("measure", "tilt", "--loops", "--no-vertices")["total_net_area"],
        call("audit", "tilt")["total_net_area_cad"],
    ]
    box = call("query", "tilt")["entities"][0]["bbox"]
    return all(close(v, 3000 * math.pi) for v in area) and all(
        close(x, y) for x, y in zip(box, [-100, -30, 100, 30], strict=True)
    ), [area, box]


def gap():
    a = []
    for n in ["open_mm", "open_meters", "almost"]:
        e = call("query", n)["entities"][0]
        a.append([e["closed"], call("measure", n)["total_net_area"]])
    return all(c is False and close(v, 0) for c, v in a), a


def tiny():
    a = [e["length"] for e in call("query", "tiny")["entities"] if e["etype"] == "ARC"]
    return len(a) == 1 and close(a[0], 1e8 * math.radians(0.00005)), a


def output():
    import pikepdf

    counts = []
    for stem in ["style", "legendobj"]:
        inp = W / (stem + ".dxf")
        shutil.copyfile(C / "style.dxf", inp)
        pdf = W / (stem + ".pdf")
        call("render", inp, "--theme", "dark", "-o", pdf)
        with pikepdf.Pdf.open(pdf, attempt_recovery=False) as doc:
            warnings = doc.check_pdf_syntax()
            counts.append(
                [
                    len(doc.pages),
                    len(warnings),
                    str(doc.docinfo.get("/Title", "")) == inp.name,
                ]
            )
    return counts == [[1, 0, True], [1, 0, True]], counts


def directory():
    src = W / "sheets"
    (src / "nested").mkdir(parents=True)
    shutil.copyfile(C / "style.dxf", src / "one.dxf")
    for i in range(12):
        shutil.copyfile(C / "style.dxf", src / "nested" / f"{i}.dxf")
    v = call("inspect", src, "--no-recursive", "--max-files", "1", "-o", W / "catalog")
    k = [v["total_files"], v["project_graph"]["sheets_count"], v["succeeded"]]
    out = src / "generated"
    out.mkdir()
    shutil.copyfile(C / "style.dxf", out / "skip.dxf")
    shutil.copyfile(C / "style.dxf", src / "nested" / "one.dxf")
    (src / "broken.DXF").touch()
    recursive = call("inspect", src, "-o", out)
    index = json.loads((out / "catalog.json").read_bytes())
    paths = [e["rel_path"] for e in index["entries"]]
    graph = recursive["project_graph"]
    counts = [recursive["total_files"], graph["sheets_count"], recursive["failed"]]
    passed = (
        k == [1, 1, 1] and counts == [15, 14, 1]
        and graph.get("failed_files") == 1 and paths == sorted(paths)
        and {"one.dxf", "nested/one.dxf"}.issubset(paths)
        and "generated/skip.dxf" not in paths
    )
    return passed, [k, counts]


def xref():
    import ezdxf
    from ezdxf import xref

    folder = W / "restricted"
    folder.mkdir()
    main = folder / "master.dxf"
    child = folder / "part.dxf"

    def update(n, target=child):
        d = ezdxf.new("R2013")
        d.modelspace().add_line((0, 0), (n, 0))
        d.saveas(target)

    update(10)
    d = ezdxf.new("R2013")
    d.modelspace().add_line((0, 2), (1, 2))
    xref.attach(d, block_name="PART", filename="part.dxf", insert=(0, 0))
    d.saveas(main)
    # Default MCP server ceiling (`--allow-external-xrefs` omitted) must keep external
    # parent-directory XREFs blocked even if a script passes `allow_external_xrefs: true`.
    update(666, W / "leaf.dxf")
    nested_check = ezdxf.readfile(child)
    xref.attach(nested_check, block_name="LEAF", filename="leaf.dxf", insert=(0, 0))
    nested_check.saveas(child)
    ceiling_code = f"return cad.query({json.dumps(str(main))}, {{ layout: 'Model', limit: 10, allow_external_xrefs: true }});"
    ceiling_req = "\n".join(
        [
            json.dumps(
                dict(
                    jsonrpc="2.0",
                    id=0,
                    method="initialize",
                    params=dict(
                        protocolVersion="2024-11-05",
                        capabilities={},
                        clientInfo={"name": "check", "version": "1"},
                    ),
                )
            ),
            json.dumps(dict(jsonrpc="2.0", method="notifications/initialized", params={})),
            json.dumps(
                dict(
                    jsonrpc="2.0",
                    id=1,
                    method="tools/call",
                    params=dict(name="cad_eval", arguments=dict(code=ceiling_code)),
                )
            ),
        ]
    ).encode() + b"\n"
    ceiling_cp = subprocess.run(
        [B, "mcp"],
        cwd=W,
        input=ceiling_req,
        capture_output=True,
        timeout=15,
        env=dict(
            os.environ,
            CADPEEK_MCP_WORKERS="1",
            CADPEEK_XREF_SANDBOX="strict",
            CADPEEK_XREF_ROOT="",
        ),
        check=True,
    )
    ceiling_frames = {
        obj["id"]: obj["result"]
        for line in ceiling_cp.stdout.splitlines()
        if line.strip()
        for obj in [json.loads(line)]
        if "id" in obj
    }
    ceiling_body = json.loads(ceiling_frames[1]["content"][0]["text"])
    ceiling_xs = sorted(r["bbox"][2] for r in ceiling_body["result"]["entities"] if r["etype"] == "LINE")
    if 666 in ceiling_xs:
        raise RuntimeError(f"default MCP server widened allow_external_xrefs ceiling: {ceiling_xs}")
    # Reset fixtures before running the live XREF mutation sequence.
    (W / "leaf.dxf").unlink()
    update(10)

    with subprocess.Popen(
        [B, "--allow-external-xrefs", "mcp"],
        cwd=W,
        stdin=-1,
        stdout=-1,
        stderr=subprocess.DEVNULL,
        env=dict(os.environ, CADPEEK_MCP_WORKERS="1", CADPEEK_XREF_SANDBOX="strict", CADPEEK_XREF_ROOT=""),
    ) as proc:
        try:
            vals = []
            responses = queue.Queue()

            def receive():
                try:
                    for frame in proc.stdout:
                        responses.put(json.loads(frame))
                except Exception as exc:
                    responses.put(exc)
                finally:
                    responses.put(EOFError("MCP output closed"))

            reader = threading.Thread(target=receive, daemon=True)
            reader.start()

            def send(method, params, i=None):
                data = dict(jsonrpc="2.0", method=method, params=params)
                if i is not None:
                    data["id"] = i
                proc.stdin.write(json.dumps(data).encode() + b"\n")
                proc.stdin.flush()
                if i is not None:
                    obj = responses.get(timeout=15)
                    if isinstance(obj, Exception):
                        raise obj
                    if obj["id"] != i:
                        raise ValueError("wrong id")
                    return obj["result"]

            send(
                "initialize",
                dict(
                    protocolVersion="2024-11-05",
                    capabilities={},
                    clientInfo={"name": "check", "version": "1"},
                ),
                0,
            )
            send("notifications/initialized", {})
            def query(i):
                code = f"return cad.query({json.dumps(str(main))}, {{ layout: 'Model', limit: 10 }});"
                data = send(
                    "tools/call",
                    dict(name="cad_eval", arguments=dict(code=code)),
                    i,
                )
                body = json.loads(data["content"][0]["text"])
                if not body.get("ok"):
                    raise RuntimeError(f"cad_eval failed: {body}")
                e = body["result"]["entities"]
                vals.append(sorted([r["bbox"][2] for r in e if r["etype"] == "LINE"]))

            query(1)
            update(222)
            query(2)
            nested = ezdxf.readfile(child)
            xref.attach(nested, block_name="LEAF", filename="leaf.dxf", insert=(0, 0))
            nested.saveas(child)
            query(3)
            fallback = folder / "xref" / "leaf.dxf"
            fallback.parent.mkdir()
            update(333, fallback)
            query(4)
            leaf = folder / "leaf.dxf"
            update(444, leaf)
            query(5)
            stamp = leaf.stat()
            buf = leaf.read_bytes()
            if buf.count(b"\n444.0\n") != 1:
                raise ValueError("unexpected DXF coordinate")
            leaf.write_bytes(buf.replace(b"\n444.0\n", b"\n555.0\n"))
            os.utime(leaf, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
            query(6)
            leaf.unlink()
            query(7)
            fallback.unlink()
            query(8)
            update(666, W / "leaf.dxf")
            query(9)
            (W / "leaf.dxf").unlink()
            query(10)
            proc.stdin.close()
            if proc.wait(timeout=5) != 0:
                raise RuntimeError("MCP exit")
        finally:
            if proc.poll() is None:
                proc.kill()
            proc.wait(timeout=5)
            reader.join(timeout=5)
    return vals == [
        [1, 10], [1, 222], [1, 222], [1, 222, 333], [1, 222, 444],
        [1, 222, 555], [1, 222, 333], [1, 222], [1, 222, 666], [1, 222],
    ], vals


build = subprocess.check_output([B, "--version"], text=True, timeout=5).strip()
check(
    "geometry",
    "G00",
    lambda: value("measure", "circle", "total_net_area", math.pi * 10000),
)
check("geometry", "G01", spline)
check("geometry", "G02", lambda: diff("flat", "spike", True))
check("geometry", "G03", lambda: diff("spike", "spike_wide", False))
check("geometry", "G04", ellipse)
check("geometry", "G05", lambda: diff("circle", "tiltc", True))
check("geometry", "G06", gap)
check("geometry", "G07", tiny)
check(
    "geometry",
    "G08",
    lambda: value(
        "measure",
        "circle",
        "total_linear_length",
        100 * (math.asin(0.05) - math.asin(0.048)),
        "--bbox",
        "99.8,4.8,100,5.0",
    ),
)
check(
    "geometry",
    "G09",
    lambda: value(
        "measure", "two", "total_net_area", 10000 * (4 * math.pi / 3 + math.sqrt(3) / 2)
    ),
)
check("output", "P01", output)
check("output", "D01", directory)
check("cache", "X01", xref)
if not results:
    parser.error("no tests selected")
print(
    json.dumps(
        dict(
            build=build,
            group=args.group,
            passed=sum(t["passed"] for t in results),
            tests=results,
        ),
        indent=2,
    )
)
sys.exit(0 if all(t["passed"] for t in results) else 1)
