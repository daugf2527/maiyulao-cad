#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Independent-oracle evaluation harness for maiyulao-cad (eval-only, NOT runtime).

Oracle chain (independent of acadrust):  DWG --ODA File Converter--> DXF --ezdxf--> facts
Candidate chain:                         DWG --maiyulao-cad CLI--> facts

Compared agent-facing facts (ModelSpace, --no-rotate):
  * texts      : TEXT / MTEXT / ATTRIB / MULTILEADER incl. block-nested (string multiset,
                 unique-string set and non-whitespace char-bag precision/recall)
  * dims       : DIMENSION count and measurement multiset
  * entities   : visible top-level entity count + per-type histogram
  * bbox       : extents deviation relative to the oracle diagonal
  * layers     : layers referenced by visible top-level entities

Outputs go to .oracle_eval/ (gitignored) because private corpora carry private paths.

Usage:
  .venv/bin/python scripts/oracle_eval.py run --name public15 tests/fixtures/public_dwgs
  .venv/bin/python scripts/oracle_eval.py run --name dev --set dev          # private list in $CADPEEK_EVAL_DATA/dev.txt
  .venv/bin/python scripts/oracle_eval.py run --name corpus --sample 60 --seed 1 /path/to/private/corpus
"""

from __future__ import annotations

import argparse
import collections
import concurrent.futures as cf
import hashlib
import json
import math
import os
import random
import shutil
import subprocess
import sys
import tempfile
import time
import unicodedata
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT_ROOT = ROOT / ".oracle_eval"
DXF_CACHE = OUT_ROOT / "dxf"
CAD_BIN = Path(
    os.environ.get("CAD_BIN")
    or (shutil.which("maiyulao-cad") if os.environ.get("ORACLE_USE_PATH_BIN") else None)
    or ROOT / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad"
)
ODA_BIN = Path(os.environ.get("ODA_BIN", Path.home() / "tools/oda/squashfs-root/usr/bin/ODAFileConverter"))

RAW_TEXT_TYPES = {"TEXT", "MTEXT", "ATTRIB", "MULTILEADER", "ACAD_PROXY_TEXT"}
DIM_TYPES = {"DIMENSION", "LARGE_RADIAL_DIMENSION", "ARC_DIMENSION"}
TYPE_ALIAS = {"POLYLINE2D": "POLYLINE", "LARGE_RADIAL_DIMENSION": "DIMENSION", "ARC_DIMENSION": "DIMENSION"}
# Pass thresholds for an agent consumer (precision matters more than recall: silent wrong > error)
TH = {
    "text_char_recall": 0.98,
    "text_char_precision": 0.98,
    "dim_count_ratio": 0.98,
    "dim_value_recall": 0.95,
    "entity_count_rel_err": 0.01,
    "bbox_dev_rel": 0.01,
}


# ----------------------------------------------------------------------------- utils
def run_group(argv, timeout, mem_mb=None, env=None):
    """Run in its own process group; on timeout SIGKILL the whole group (no orphaned
    grandchildren). Optional RLIMIT_AS cap so decompression bombs fail fast."""
    import resource
    import signal

    def limits():
        if mem_mb:
            b = mem_mb * 1024 * 1024
            resource.setrlimit(resource.RLIMIT_AS, (b, b))

    p = subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE, stdin=subprocess.DEVNULL,
                         text=True, start_new_session=True, preexec_fn=limits, env=env)
    try:
        out, err = p.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(p.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        p.communicate()
        raise
    return subprocess.CompletedProcess(argv, p.returncode, out, err)


def sha16(p: Path) -> str:
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()[:16]


# Chinese rebar-grade SHX codes (%%130..%%133) that ezdxf leaves undecoded. Both sides are
# reduced to a neutral token so oracle noise does not count as a candidate error.
_REBAR = {"%%130": "\uE130", "%%131": "\uE131", "%%132": "\uE132", "%%133": "\uE133", "%%134": "\uE134"}
# candidate emits Φ(Ⅰ..Ⅳ)/Φ(R); NFKC folds Ⅲ -> "III", so match after NFKC, longest first
_REBAR_CAD = [("Φ(III)", "\uE132"), ("Φ(II)", "\uE131"), ("Φ(IV)", "\uE133"), ("Φ(I)", "\uE130"), ("Φ(R)", "\uE134")]


def canon(s: str) -> str:
    s = unicodedata.normalize("NFKC", s or "")
    for k, v in _REBAR.items():
        s = s.replace(k, v)
    for k, v in _REBAR_CAD:
        s = s.replace(k, v)
    return "".join(" " if unicodedata.category(ch) == "Cc" else ch for ch in s)


def norm_text(s: str) -> str:
    return " ".join(canon(s).split())


def char_bag(strings) -> collections.Counter:
    c: collections.Counter = collections.Counter()
    for s in strings:
        c.update(ch for ch in canon(s) if not ch.isspace())
    return c


def pr(a: collections.Counter, b: collections.Counter):
    """precision/recall of candidate bag `a` against oracle bag `b`."""
    inter = sum((a & b).values())
    na, nb = sum(a.values()), sum(b.values())
    prec = inter / na if na else (1.0 if nb == 0 else 0.0)
    rec = inter / nb if nb else (1.0 if na == 0 else 0.0)
    return round(prec, 4), round(rec, 4)


# ----------------------------------------------------------------------------- ODA
class Xvfb:
    def __enter__(self):
        for n in range(170, 230):
            if not Path(f"/tmp/.X{n}-lock").exists() and not Path(f"/tmp/.X11-unix/X{n}").exists():
                self.disp = f":{n}"
                break
        self.proc = subprocess.Popen(
            ["Xvfb", self.disp, "-screen", "0", "1024x768x24", "-nolisten", "tcp"],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        time.sleep(1.5)
        return self

    def __exit__(self, *exc):
        self.proc.terminate()
        try:
            self.proc.wait(5)
        except subprocess.TimeoutExpired:
            self.proc.kill()


def oda_convert(dwgs: list[Path], chunk: int = 40, timeout: int = 900) -> dict[Path, Path | None]:
    """Convert DWGs to DXF (ACAD2018) via ODA, cached by content hash."""
    DXF_CACHE.mkdir(parents=True, exist_ok=True)
    result: dict[Path, Path | None] = {}
    todo: list[tuple[Path, str]] = []
    for p in dwgs:
        h = sha16(p)
        dxf = DXF_CACHE / f"{h}.dxf"
        if dxf.is_file() and dxf.stat().st_size > 0:
            result[p] = dxf
        else:
            todo.append((p, h))
    if not todo:
        return result
    env = dict(os.environ, QT_QPA_PLATFORM="xcb")
    env.pop("WAYLAND_DISPLAY", None)
    with Xvfb() as xv:
        env["DISPLAY"] = xv.disp
        for i in range(0, len(todo), chunk):
            part = todo[i:i + chunk]
            with tempfile.TemporaryDirectory(prefix="oda_in_") as din, tempfile.TemporaryDirectory(prefix="oda_out_") as dout:
                for p, h in part:  # ASCII names: ODA is fragile with CJK/space paths
                    shutil.copyfile(p, Path(din) / f"{h}.dwg")
                t0 = time.time()
                try:
                    run_group([str(ODA_BIN), din, dout, "ACAD2018", "DXF", "0", "1", "*.dwg"],
                              timeout=timeout, env=env)
                except subprocess.TimeoutExpired:
                    print(f"[oda] chunk {i} timeout", file=sys.stderr)
                for p, h in part:
                    out = Path(dout) / f"{h}.dxf"
                    if out.is_file() and out.stat().st_size > 0:
                        shutil.move(str(out), DXF_CACHE / f"{h}.dxf")
                        result[p] = DXF_CACHE / f"{h}.dxf"
                    else:
                        result[p] = None
                print(f"[oda] {i + len(part)}/{len(todo)} converted ({time.time() - t0:.1f}s)", file=sys.stderr)
    return result


# ----------------------------------------------------------------------------- oracle (ezdxf)
def oracle_facts(dxf_path: str) -> dict:
    import ezdxf
    from ezdxf import bbox as ebbox
    from ezdxf import recover
    from ezdxf.tools.text import plain_mtext

    doc, auditor = recover.readfile(dxf_path)
    msp = doc.modelspace()
    layer_state = {}
    for lay in doc.layers:
        layer_state[lay.dxf.name.upper()] = lay.is_off() or lay.is_frozen()

    def hidden(e, parent_layer=None) -> bool:
        if e.dxf.get("invisible", 0):
            return True
        lname = (e.dxf.get("layer", "0") or "0").upper()
        if lname == "0" and parent_layer:
            lname = parent_layer
        return layer_state.get(lname, False)

    texts: list[str] = []
    dims: list[dict] = []
    nested_dims = 0

    def text_of(e) -> str | None:
        t = e.dxftype()
        try:
            if t in ("TEXT", "ATTRIB"):
                return e.plain_text()
            if t == "MTEXT":
                return e.plain_text()
            if t == "MULTILEADER":
                ctx = e.context
                if ctx.mtext is not None:
                    return plain_mtext(ctx.mtext.default_content)
        except Exception:
            return None
        return None

    def dim_of(e) -> dict:
        alt = None
        try:
            m = e.get_measurement()
            if hasattr(m, "x"):  # ordinate: Vec3 delta; bit 64 => X-type
                m = abs(m.x) if (e.dxf.get("dimtype", 0) & 64) else abs(m.y)
            m = float(m)
            if e.dxftype() == "DIMENSION" and (e.dimtype in (2, 5)):  # angular: quadrant ambiguity
                alt = [(s * m + k) % 360.0 for s, k in ((-1, 360.0), (-1, 180.0), (1, 180.0))]
        except Exception:
            m = None
        return {"type": int(e.dimtype) if e.dxftype() == "DIMENSION" else -1, "measurement": m, "alt": alt,
                "override": e.dxf.get("text", "")}

    def walk(entities, depth: int, parent_layer: str | None):
        nonlocal nested_dims
        for e in entities:
            t = e.dxftype()
            if t == "ATTDEF":
                continue
            if hidden(e, parent_layer):
                continue
            if t in RAW_TEXT_TYPES:
                s = text_of(e)
                if s is not None and s.strip():
                    texts.append(s)
            elif t in DIM_TYPES:
                if depth == 0:
                    dims.append(dim_of(e))
                else:
                    nested_dims += 1
            elif t == "INSERT" and depth < 16:
                lname = (e.dxf.get("layer", "0") or "0").upper()
                inserts = list(e.multi_insert()) if e.mcount > 1 else [e]
                for ins in inserts:
                    for a in ins.attribs:
                        if not a.is_invisible and not hidden(a, lname):
                            s = text_of(a)
                            if s is not None and s.strip():
                                texts.append(s)
                    try:
                        walk(ins.virtual_entities(), depth + 1, lname)
                    except Exception:
                        pass

    walk(msp, 0, None)

    # ezdxf does not yield MULTILEADER from INSERT.virtual_entities(): add block-owned ones
    # whose block is referenced (directly or nested) from visible ModelSpace INSERTs.
    used_blocks: set[str] = set()

    def collect_blocks(layout, depth=0):
        for e in layout:
            if e.dxftype() == "INSERT" and depth < 16 and not hidden(e):
                n = e.dxf.name
                if n not in used_blocks:
                    used_blocks.add(n)
                    blk = doc.blocks.get(n)
                    if blk is not None:
                        collect_blocks(blk, depth + 1)

    collect_blocks(msp)
    for n in used_blocks:
        blk = doc.blocks.get(n)
        if blk is None:
            continue
        for e in blk:
            if e.dxftype() == "MULTILEADER" and not hidden(e):
                s = text_of(e)
                if s and s.strip():
                    texts.append(s)

    top_types: collections.Counter = collections.Counter()
    layers_used: set[str] = set()
    visible_top = []
    for e in msp:
        if hidden(e):
            continue
        visible_top.append(e)
        t = e.dxftype()
        if t == "POLYLINE":
            t = "POLYFACE" if e.is_poly_face_mesh else ("POLYGON_MESH" if e.is_polygon_mesh else
                                                         ("POLYLINE3D" if e.is_3d_polyline else "POLYLINE2D"))
        top_types[TYPE_ALIAS.get(t, t)] += 1
        layers_used.add(e.dxf.get("layer", "0"))

    bb = None
    try:
        ext = ebbox.extents(visible_top, fast=True)
        if ext.has_data:
            bb = [ext.extmin.x, ext.extmin.y, ext.extmax.x, ext.extmax.y]
    except Exception as ex:  # pragma: no cover
        bb = None
    hdr = doc.header
    return {
        "dxfversion": doc.dxfversion,
        "insunits": hdr.get("$INSUNITS", 0),
        "audit_errors": len(auditor.errors),
        "texts": texts,
        "dims": dims,
        "nested_dims": nested_dims,
        "top_types": dict(top_types),
        "visible_top": len(visible_top),
        "layers_used": sorted(layers_used),
        "bbox": bb,
    }


# ----------------------------------------------------------------------------- candidate (maiyulao-cad)
def cad_json(*args: str, timeout: int = 300) -> dict:
    p = run_group([str(CAD_BIN), *args, "--json"], timeout=timeout, mem_mb=int(os.environ.get("EVAL_MEM_MB", "6144")))
    if p.returncode != 0:
        raise RuntimeError(f"rc={p.returncode}: {p.stderr[-400:]}")
    return json.loads(p.stdout)


def cad_query_all(dwg: str, etype: str) -> list[dict]:
    out, offset = [], 0
    while True:
        d = cad_json("query", dwg, "--layout", "Model", "--no-rotate", "--type", etype,
                     "--offset", str(offset), "--limit", "5000")
        out.extend(d.get("entities") or [])
        nxt = d.get("next_offset")
        if not d.get("truncated") or nxt is None or nxt <= offset:
            break
        offset = nxt
    return out


def candidate_facts(dwg: str) -> dict:
    ins = cad_json("inspect", dwg, "--layout", "Model", "--no-rotate")["inspect"]
    txt = cad_query_all(dwg, "ANY_TEXT")
    raw = [t for t in txt if (t.get("etype") or "").upper() in RAW_TEXT_TYPES]
    dims = cad_query_all(dwg, "DIMENSION")
    bb = ins.get("extents_bbox") or ins.get("bbox")
    sbb = ins.get("sheet_bbox") or ins.get("bbox")
    return {
        "version_code": (ins.get("probe") or {}).get("version_code"),
        "active_layout": ins.get("active_layout"),
        "visible_entities": ins.get("visible_entities"),
        "entity_types": ins.get("entity_types") or {},
        "layers_used": sorted((ins.get("layers_counts") or {}).keys()),
        "bbox": [bb["xmin"], bb["ymin"], bb["xmax"], bb["ymax"]] if bb else None,
        "sheet_bbox": [sbb["xmin"], sbb["ymin"], sbb["xmax"], sbb["ymax"]] if sbb else None,
        "bbox_outliers_excluded": ins.get("bbox_outliers_excluded", 0),
        "texts": [t.get("text") or "" for t in raw],
        "texts_etypes": dict(collections.Counter((t.get("etype") or "").upper() for t in txt)),
        "inspect_texts_total": ins.get("texts_total"),
        "dims": [{"measured": d.get("measured_cad", d.get("length")), "etype": d.get("etype")} for d in dims],
        "inspect_dims_total": ins.get("dims_total"),
        "recovered_errors": (ins.get("probe") or {}).get("recovered_errors"),
        "unknown_entities": (ins.get("probe") or {}).get("unknown_entities"),
    }


# ----------------------------------------------------------------------------- compare
def compare(o: dict, c: dict) -> dict:
    m: dict = {}
    # texts
    ob, cb = char_bag(o["texts"]), char_bag(c["texts"])
    m["text_char_precision"], m["text_char_recall"] = pr(cb, ob)
    os_, cs_ = collections.Counter(map(norm_text, o["texts"])), collections.Counter(map(norm_text, c["texts"]))
    m["text_str_precision"], m["text_str_recall"] = pr(cs_, os_)
    ou, cu = collections.Counter(set(os_)), collections.Counter(set(cs_))
    m["text_uniq_precision"], m["text_uniq_recall"] = pr(cu, ou)
    m["n_texts_oracle"], m["n_texts_cad"] = len(o["texts"]), len(c["texts"])
    m["missing_text_samples"] = [s for s in (os_ - cs_).elements()][:8]
    m["extra_text_samples"] = [s for s in (cs_ - os_).elements()][:8]
    # dims
    nd_o, nd_c = len(o["dims"]), len(c["dims"])
    m["n_dims_oracle"], m["n_dims_cad"], m["n_dims_nested_oracle"] = nd_o, nd_c, o.get("nested_dims", 0)
    m["dim_count_ratio"] = round(min(nd_o, nd_c) / max(nd_o, nd_c), 4) if max(nd_o, nd_c) else 1.0

    def r(v):
        return None if v is None or not math.isfinite(v) else round(float(v), 2)

    dv_c = collections.Counter(r(d["measured"]) for d in c["dims"] if isinstance(d.get("measured"), (int, float)))
    dv_o: collections.Counter = collections.Counter()
    for d in o["dims"]:
        if d["measurement"] is None:
            continue
        v = r(d["measurement"])
        if d.get("alt") and dv_c.get(v, 0) == 0:
            for a in d["alt"]:  # ezdxf picks a quadrant by arc location; AutoCAD's rendered text is the arbiter
                if dv_c.get(r(a), 0) > 0:
                    v = r(a)
                    break
        dv_o[v] += 1
    m["dim_value_precision"], m["dim_value_recall"] = pr(dv_c, dv_o)
    # entities
    vo, vc = o["visible_top"], c["visible_entities"] or 0
    m["n_entities_oracle"], m["n_entities_cad"] = vo, vc
    m["entity_count_rel_err"] = round(abs(vc - vo) / max(vo, 1), 4)
    ot = collections.Counter(o["top_types"])
    ct: collections.Counter = collections.Counter()
    for k, v in (c["entity_types"] or {}).items():
        ct[TYPE_ALIAS.get(k, k)] += v
    keys = set(ot) | set(ct)
    m["type_deltas"] = {k: ct.get(k, 0) - ot.get(k, 0) for k in sorted(keys) if ct.get(k, 0) != ot.get(k, 0)}
    # bbox
    if o["bbox"] and c["bbox"]:
        diag = math.hypot(o["bbox"][2] - o["bbox"][0], o["bbox"][3] - o["bbox"][1]) or 1.0
        m["bbox_dev_rel"] = round(max(abs(a - b) for a, b in zip(o["bbox"], c["bbox"])) / diag, 4)
    else:
        m["bbox_dev_rel"] = None if (o["bbox"] is None and c["bbox"] is None) else 1.0
    # layers
    lo, lc = set(o["layers_used"]), set(c["layers_used"])
    m["layers_missing"] = sorted(lo - lc)[:10]
    m["layers_extra"] = sorted(lc - lo)[:10]
    # verdict
    fails = []
    for k, th in TH.items():
        v = m.get(k)
        if v is None:
            continue
        bad = v > th if k.endswith(("rel_err", "dev_rel")) else v < th
        if bad:
            fails.append(k)
    m["fails"] = fails
    return m


# ----------------------------------------------------------------------------- worker / driver
def worker(dwg: str, dxf: str, out: str) -> None:
    row: dict = {"dwg": dwg}
    t0 = time.time()
    try:
        o = oracle_facts(dxf)
        row["t_oracle"] = round(time.time() - t0, 2)
    except Exception as ex:
        row["error"] = f"oracle: {type(ex).__name__}: {ex}"[:500]
        Path(out).write_text(json.dumps(row, ensure_ascii=False))
        return
    t1 = time.time()
    try:
        c = candidate_facts(dwg)
        row["t_cad"] = round(time.time() - t1, 2)
    except Exception as ex:
        row["error"] = f"cad: {type(ex).__name__}: {ex}"[:500]
        row["oracle_summary"] = {"texts": len(o["texts"]), "dims": len(o["dims"]), "visible_top": o["visible_top"]}
        Path(out).write_text(json.dumps(row, ensure_ascii=False))
        return
    row["meta"] = {"version": c["version_code"], "dxfversion": o["dxfversion"], "insunits": o["insunits"],
                   "oda_audit_errors": o["audit_errors"], "cad_recovered_errors": c["recovered_errors"],
                   "cad_unknown_entities": c["unknown_entities"], "cad_text_etypes": c["texts_etypes"],
                   "inspect_texts_total": c["inspect_texts_total"], "inspect_dims_total": c["inspect_dims_total"]}
    row["metrics"] = compare(o, c)
    Path(out).write_text(json.dumps(row, ensure_ascii=False))


def collect(paths: list[str], sample: int | None, seed: int) -> list[Path]:
    files: list[Path] = []
    for p in paths:
        pp = Path(p).expanduser()
        if pp.is_file():
            files.append(pp)
        else:
            files.extend(sorted(q for q in pp.rglob("*") if q.suffix.lower() == ".dwg" and q.is_file()))
    # dedup by content
    seen, uniq = set(), []
    for f in files:
        try:
            h = sha16(f)
        except OSError:
            continue
        if h not in seen:
            seen.add(h)
            uniq.append(f)
    if sample and sample < len(uniq):
        # stratify by parent directory so one huge folder cannot dominate
        rnd = random.Random(seed)
        groups: dict[Path, list[Path]] = collections.defaultdict(list)
        for f in uniq:
            groups[f.parent].append(f)
        for g in groups.values():
            rnd.shuffle(g)
        order = list(groups)
        rnd.shuffle(order)
        picked: list[Path] = []
        while len(picked) < sample:
            progressed = False
            for k in order:
                if groups[k] and len(picked) < sample:
                    picked.append(groups[k].pop())
                    progressed = True
            if not progressed:
                break
        uniq = picked
    return uniq


def summarize(rows: list[dict], name: str) -> str:
    ok = [r for r in rows if "metrics" in r]
    errs = [r for r in rows if "error" in r]
    lines = [f"# Oracle eval `{name}`", "",
             f"- files: {len(rows)} · compared: {len(ok)} · errors: {len(errs)}",
             f"- oracle: ODA File Converter → DXF(ACAD2018) → ezdxf; candidate: `{CAD_BIN.name}` (ModelSpace, --no-rotate)",
             f"- thresholds: `{json.dumps(TH)}`", ""]

    def stat(k):
        vals = sorted(r["metrics"][k] for r in ok if r["metrics"].get(k) is not None)
        if not vals:
            return "-"
        mean = sum(vals) / len(vals)
        return f"mean {mean:.4f} · p10 {vals[max(0, len(vals) // 10)]:.4f} · min {vals[0]:.4f}" if not k.endswith(("rel_err", "dev_rel")) \
            else f"mean {mean:.4f} · p90 {vals[min(len(vals) - 1, len(vals) * 9 // 10)]:.4f} · max {vals[-1]:.4f}"

    lines += ["## Aggregate", "", "| metric | value |", "|---|---|"]
    for k in ["text_char_recall", "text_char_precision", "text_uniq_recall", "text_uniq_precision", "text_str_recall",
              "text_str_precision", "dim_count_ratio", "dim_value_recall", "dim_value_precision",
              "entity_count_rel_err", "bbox_dev_rel"]:
        lines.append(f"| {k} | {stat(k)} |")
    fail_counter = collections.Counter(f for r in ok for f in r["metrics"]["fails"])
    n_pass = sum(1 for r in ok if not r["metrics"]["fails"])
    lines += ["", f"**Full pass: {n_pass}/{len(ok)}**", "", "| failing check | files |", "|---|---|"]
    lines += [f"| {k} | {v} |" for k, v in fail_counter.most_common()]
    td: collections.Counter = collections.Counter()
    for r in ok:
        for k, v in r["metrics"]["type_deltas"].items():
            td[k] += v
    lines += ["", "## Entity-type deltas (cad − oracle, summed)", "", "| type | delta |", "|---|---|"]
    lines += [f"| {k} | {v:+d} |" for k, v in sorted(td.items(), key=lambda kv: -abs(kv[1]))[:25]]
    lines += ["", "## Worst files", "", "| file | fails | char R/P | dims o/c | ents o/c | bbox dev |", "|---|---|---|---|---|---|"]
    worst = sorted(ok, key=lambda r: (-len(r["metrics"]["fails"]), r["metrics"]["text_char_recall"]))[:25]
    for r in worst:
        m = r["metrics"]
        lines.append(f"| `{Path(r['dwg']).name}` | {','.join(m['fails']) or '-'} | {m['text_char_recall']}/{m['text_char_precision']} "
                     f"| {m['n_dims_oracle']}/{m['n_dims_cad']} | {m['n_entities_oracle']}/{m['n_entities_cad']} | {m['bbox_dev_rel']} |")
    if errs:
        lines += ["", "## Errors", ""] + [f"- `{Path(r['dwg']).name}`: {r['error'][:200]}" for r in errs]
    return "\n".join(lines) + "\n"


def run(args) -> None:
    paths = list(args.paths)
    if args.set:
        data = Path(os.environ.get("CADPEEK_EVAL_DATA", Path.home() / ".config" / "cadpeek-eval"))
        lst = data / f"{args.set}.txt"
        if not lst.is_file():
            sys.exit(f"dataset list not found: {lst}")
        paths += [l.strip() for l in lst.read_text(encoding="utf-8").splitlines() if l.strip()]
    if not paths:
        sys.exit("no input: pass paths and/or --set NAME")
    files = collect(paths, args.sample, args.seed)
    print(f"[eval] {len(files)} DWG files", file=sys.stderr)
    run_dir = OUT_ROOT / "runs" / args.name
    (run_dir / "rows").mkdir(parents=True, exist_ok=True)
    conv = oda_convert(files)
    jobs = []
    rows: list[dict] = []
    for f in files:
        dxf = conv.get(f)
        if dxf is None:
            rows.append({"dwg": str(f), "error": "oda: conversion failed (oracle unavailable)"})
            continue
        jobs.append((f, dxf, run_dir / "rows" / f"{sha16(f)}.json"))

    def one(job):
        f, dxf, out = job
        try:
            run_group([sys.executable, __file__, "worker", str(f), str(dxf), str(out)], timeout=args.timeout)
            return json.loads(out.read_text())
        except subprocess.TimeoutExpired:
            return {"dwg": str(f), "error": f"timeout>{args.timeout}s"}
        except Exception as ex:
            return {"dwg": str(f), "error": f"driver: {ex}"}

    with cf.ThreadPoolExecutor(args.jobs) as ex:
        for i, row in enumerate(ex.map(one, jobs), 1):
            rows.append(row)
            if i % 10 == 0:
                print(f"[eval] {i}/{len(jobs)}", file=sys.stderr)
    with open(run_dir / "results.jsonl", "w", encoding="utf-8") as fh:
        for r in rows:
            fh.write(json.dumps(r, ensure_ascii=False) + "\n")
    md = summarize(rows, args.name)
    (run_dir / "summary.md").write_text(md, encoding="utf-8")
    ok_rows = [r for r in rows if "metrics" in r]
    err_rows = [r for r in rows if "error" in r]
    full_pass = sum(1 for r in ok_rows if not (r.get("metrics") or {}).get("fails"))
    summary_obj = {
        "name": args.name,
        "total_files": len(rows),
        "compared": len(ok_rows),
        "errors": len(err_rows),
        "full_pass": full_pass,
        "rows": rows,
    }
    (run_dir / "summary.json").write_text(
        json.dumps(summary_obj, ensure_ascii=False, indent=2),
        encoding="utf-8",
    )
    print(md)
    print(f"[eval] written {run_dir}", file=sys.stderr)


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("paths", nargs="*")
    r.add_argument("--set", help="dataset list name resolved in $CADPEEK_EVAL_DATA/<name>.txt")
    r.add_argument("--name", required=True)
    r.add_argument("--sample", type=int)
    r.add_argument("--seed", type=int, default=20261210)
    r.add_argument("--jobs", type=int, default=6)
    r.add_argument("--timeout", type=int, default=600)
    w = sub.add_parser("worker")
    w.add_argument("dwg")
    w.add_argument("dxf")
    w.add_argument("out")
    a = ap.parse_args()
    if a.cmd == "worker":
        worker(a.dwg, a.dxf, a.out)
    else:
        if not CAD_BIN.is_file():
            sys.exit(f"missing {CAD_BIN}; build release first")
        if not ODA_BIN.is_file():
            sys.exit(f"missing ODA File Converter at {ODA_BIN} (set ODA_BIN)")
        run(a)


if __name__ == "__main__":
    main()
