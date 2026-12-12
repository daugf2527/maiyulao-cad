#!/usr/bin/env python3
"""Round-2 probes for maiyulao-cad (eval-only).

  determinism  : same input, 3 separate processes -> byte-identical JSON?
  paginate     : query ANY_TEXT paged (limit 13) == single call? texts_total consistency
  formats      : cadpeek(DWG) vs cadpeek(ODA DXF) parity
  metamorphic  : translate / scale x2 / rotate 30deg applied to DXF -> invariants hold?
  takeoff      : measure.total_linear_length vs ezdxf recomputation
"""
import collections, concurrent.futures as cf, hashlib, json, math, os, subprocess, sys, tempfile
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import common
from saferun import safe_run

B = common.cad_bin()
ROOT = common.OUT
OUT = common.PROBES
RAW_TEXT = {"TEXT", "MTEXT", "ATTRIB", "MULTILEADER"}


def sha16(p):
    return hashlib.sha256(Path(p).read_bytes()).hexdigest()[:16]


def cad(*args, timeout=300, raw=False):
    r = safe_run([B, *args, "--json"], timeout=timeout)
    if r["rc"] != 0:
        raise RuntimeError(f"rc={r['rc']} {r['err'][-300:]}")
    return r["out"] if raw else json.loads(r["out"])


def q_all(path, etype="ANY_TEXT", limit=5000, extra=()):
    out, off = [], 0
    while True:
        d = cad("query", path, "--type", etype, "--offset", str(off), "--limit", str(limit), *extra)
        out.extend(d.get("entities") or [])
        nxt = d.get("next_offset")
        if not d.get("truncated") or nxt is None or nxt <= off:
            return out, d.get("total")
        off = nxt


def sample_files(n=None, max_kb=None):
    fs = common.dataset(os.environ.get("EVAL_SET", "public"))
    if max_kb:
        fs = [f for f in fs if Path(f).stat().st_size <= max_kb * 1024]
    fs.sort(key=lambda f: sha16(f))
    return fs[:n] if n else fs


def diff_keys(a, b, prefix=""):
    """first-level JSON paths whose values differ."""
    if isinstance(a, dict) and isinstance(b, dict):
        ks = []
        for k in sorted(set(a) | set(b)):
            if a.get(k) != b.get(k):
                ks.append(prefix + k)
        return ks
    return [prefix or "<root>"] if a != b else []


def canon(v):
    """order-insensitive canonical form (lists sorted by json repr)."""
    if isinstance(v, dict):
        return {k: canon(x) for k, x in v.items()}
    if isinstance(v, list):
        return sorted((canon(x) for x in v), key=lambda x: json.dumps(x, sort_keys=True, ensure_ascii=False))
    return v


# ----------------------------------------------------------------------------- determinism
def p_determinism(f):
    res = {"f": f}
    for name, args in [("inspect", ("inspect", f)), ("query_text", ("query", f, "--type", "ANY_TEXT", "--limit", "100000")),
                       ("measure", ("measure", f)), ("audit", ("audit", f))]:
        outs = []
        for i in range(3):
            env = dict(os.environ, RAYON_NUM_THREADS=str([1, 16, 4][i]))
            r = safe_run([B, *args, "--json"], timeout=300, env=env)
            if r["rc"] != 0 or not r["out"] or json.loads(r["out"]).get("ok") is False:
                raise RuntimeError(f"{name}: invalid response rc={r['rc']}, threads={env['RAYON_NUM_THREADS']}")
            outs.append(r["out"])
        if len(set(outs)) == 1:
            res[name] = "identical"
        else:
            js = [json.loads(o) for o in outs]
            ks = set()
            for j in js[1:]:
                a0, a1 = js[0], j
                if len(a0) == 1 and isinstance(next(iter(a0.values())), dict):  # unwrap {"inspect": {...}}
                    a0, a1 = next(iter(a0.values())), next(iter(a1.values()))
                ks |= set(diff_keys(a0, a1))
            order_only = all(canon(js[0]) == canon(j) for j in js[1:])
            res[name] = {"order_only": order_only, "keys": sorted(ks)[:12]}
    return res


# ----------------------------------------------------------------------------- pagination
def p_paginate(f):
    full = cad("query", f, "--type", "ANY_TEXT", "--limit", "100000")
    paged, total = q_all(f, "ANY_TEXT", limit=13)
    key = lambda e: (
        e.get("handle_hex"),
        e.get("etype"),
        e.get("text"),
        tuple(e.get("block_path") or []),
        tuple(e.get("insert_handle_path") or []),
        e.get("sub_id"),
    )
    fk, pk = [key(e) for e in full["entities"]], [key(e) for e in paged]
    ins = cad("inspect", f)["inspect"]
    raw_types = collections.Counter(e["etype"] for e in full["entities"])
    return {"f": f, "full_total": full.get("total"), "full_n": len(fk), "paged_n": len(pk),
            "same_sequence": fk == pk, "same_multiset": collections.Counter(fk) == collections.Counter(pk),
            "dups_in_paged": sum(v - 1 for v in collections.Counter(pk).values() if v > 1),
            "inspect_texts_total": ins.get("texts_total"), "inspect_texts_len": len(ins.get("texts") or []),
            "query_types": dict(raw_types)}


# ----------------------------------------------------------------------------- formats
def facts(path):
    ins = cad("inspect", path, "--layout", "Model", "--no-rotate")["inspect"]
    txt, _ = q_all(path, "ANY_TEXT", extra=("--layout", "Model", "--no-rotate"))
    dims, _ = q_all(path, "DIMENSION", extra=("--layout", "Model", "--no-rotate"))
    me = cad("measure", path, "--layout", "Model", "--no-rotate")
    tb = ins.get("title_block") or {}
    return {
        "vis": ins.get("visible_entities"), "types": ins.get("entity_types") or {},
        "texts": sorted((t.get("text") or "") for t in txt if t.get("etype") in RAW_TEXT),
        "texts_all_types": dict(collections.Counter(t.get("etype") for t in txt)),
        "dims": sorted(round(d.get("length") or 0, 3) for d in dims),
        "bbox": ins.get("bbox"), "frames": (ins.get("frames") or {}).get("frame_count"),
        "len": me.get("total_linear_length"), "area": me.get("total_net_area"),
        "tb": {k: tb.get(k) for k in ("drawing_title", "drawing_no", "scale", "date")},
        "design_notes": len(ins.get("design_notes") or []), "tables": len(ins.get("grid_tables") or []) + len(ins.get("native_tables") or []),
        "callouts": ins.get("callout_clusters_total"), "sub_views": len(ins.get("sub_views") or []),
    }


def rel(a, b):
    if a is None or b is None:
        return None
    return abs(a - b) / max(abs(a), abs(b), 1e-9)


def p_formats(f):
    dxf = common.dxf_for(f)
    a, b = facts(f), facts(str(dxf))
    out = {"f": f}
    out["vis"] = (a["vis"], b["vis"])
    out["type_deltas"] = {k: (b["types"].get(k, 0) - a["types"].get(k, 0)) for k in set(a["types"]) | set(b["types"])
                          if a["types"].get(k, 0) != b["types"].get(k, 0)}
    ca, cb = collections.Counter(a["texts"]), collections.Counter(b["texts"])
    out["texts_only_dwg"] = list((ca - cb).elements())[:5]
    out["texts_only_dxf"] = list((cb - ca).elements())[:5]
    out["n_texts"] = (len(a["texts"]), len(b["texts"]))
    out["dims_equal"] = a["dims"] == b["dims"]
    out["n_dims"] = (len(a["dims"]), len(b["dims"]))
    out["len_rel"] = rel(a["len"], b["len"])
    out["area_rel"] = rel(a["area"], b["area"])
    if a["bbox"] and b["bbox"]:
        d = math.hypot(a["bbox"]["width"], a["bbox"]["height"]) or 1
        out["bbox_dev"] = round(max(abs(a["bbox"][k] - b["bbox"][k]) for k in ("xmin", "ymin", "xmax", "ymax")) / d, 4)
    for k in ("frames", "tb", "design_notes", "tables", "callouts", "sub_views"):
        if a[k] != b[k]:
            out[f"{k}_diff"] = (a[k], b[k])
    return out


# ----------------------------------------------------------------------------- metamorphic
def transform_dxf(src, kind, dst):
    import ezdxf
    from ezdxf.math import Matrix44
    doc = ezdxf.readfile(src)
    rot_deg = 0.0
    if kind == "translate":
        m = Matrix44.translate(1_000_000.0, -2_000_000.0, 0)
    elif kind == "scale2":
        m = Matrix44.scale(2.0, 2.0, 2.0)
    elif kind == "scale0.5":
        m = Matrix44.scale(0.5, 0.5, 0.5)
    elif kind == "rot30":
        rot_deg = 30.0
        m = Matrix44.z_rotate(math.radians(30))
    elif kind == "rot90":
        rot_deg = 90.0
        m = Matrix44.z_rotate(math.radians(90))
    else:
        raise ValueError(f"unknown transform kind: {kind}")
    fails = collections.Counter()
    for e in list(doc.modelspace()):
        try:
            old_angle = e.dxf.get("angle", 0.0) if e.dxftype() == "DIMENSION" else None
            e.transform(m)
            # Work around ezdxf bug: z_rotate omits rotating linear DIMENSION angle when default 0.0
            if rot_deg and e.dxftype() == "DIMENSION" and (e.dxf.get("dimtype", 0) & 7) == 0:
                if abs((e.dxf.get("angle", 0.0) - old_angle) % 360.0) < 1e-3:
                    e.dxf.angle = (old_angle + rot_deg) % 360.0
        except Exception:
            fails[e.dxftype()] += 1
    doc.saveas(dst)
    return dict(fails)


def p_metamorphic(f):
    dxf = str(common.dxf_for(f))
    base = facts(dxf)
    base_audit = cad("audit", dxf, "--layout", "Model", "--no-rotate")
    out = {"f": f, "checks": {}}
    kinds = os.environ.get("META_KINDS", "translate,scale2,scale0.5,rot30,rot90").split(",")
    with tempfile.TemporaryDirectory() as td:
        for kind in [k.strip() for k in kinds if k.strip()]:
            dst = os.path.join(td, f"{kind}.dxf")
            try:
                fails = transform_dxf(dxf, kind, dst)
                t = facts(dst)
                ta = cad("audit", dst, "--layout", "Model", "--no-rotate")
            except Exception as ex:
                out["checks"][kind] = {"error": repr(ex)[:200]}
                continue
            s = 2.0 if kind == "scale2" else (0.5 if kind == "scale0.5" else 1.0)
            c = {"untransformable": fails}
            c["texts_equal"] = base["texts"] == t["texts"]
            if not c["texts_equal"]:
                cb, ct = collections.Counter(base["texts"]), collections.Counter(t["texts"])
                c["texts_lost"] = list((cb - ct).elements())[:4]
                c["texts_new"] = list((ct - cb).elements())[:4]
            c["n_dims"] = (len(base["dims"]), len(t["dims"]))
            bd, td_ = collections.Counter(round(x * s, 2) for x in base["dims"]), collections.Counter(round(x, 2) for x in t["dims"])
            c["dims_value_match"] = round(sum((bd & td_).values()) / max(sum(bd.values()), 1), 3)
            c["len_rel"] = rel((base["len"] or 0) * s, t["len"])
            c["area_rel"] = rel((base["area"] or 0) * s * s, t["area"])
            c["vis"] = (base["vis"], t["vis"])
            for k in ("frames", "tb", "design_notes", "tables", "callouts", "sub_views"):
                if base[k] != t[k]:
                    c[f"{k}_diff"] = (base[k], t[k])
            if base["bbox"] and t["bbox"] and not kind.startswith("rot"):
                bw, bh = base["bbox"]["width"] * s, base["bbox"]["height"] * s
                c["bbox_wh_rel"] = round(max(rel(bw, t["bbox"]["width"]), rel(bh, t["bbox"]["height"])), 5)
            for k in ("drawing_regime", "total_dims"):
                if base_audit.get(k) != ta.get(k):
                    c[f"audit_{k}_diff"] = (base_audit.get(k), ta.get(k))
            nf = lambda a: len(a.get("findings") or a.get("issues") or [])
            if nf(base_audit) != nf(ta):
                c["audit_findings_n"] = (nf(base_audit), nf(ta))
            out["checks"][kind] = c
    return out


# ----------------------------------------------------------------------------- takeoff
def oracle_length(dxf):
    from ezdxf import recover
    doc, _ = recover.readfile(dxf)
    off = {l.dxf.name.upper() for l in doc.layers if l.is_off() or l.is_frozen()}
    per = collections.Counter(); per_top = collections.Counter()

    def length(e):
        t = e.dxftype()
        try:
            if t == "LINE":
                return (e.dxf.end - e.dxf.start).magnitude
            if t == "CIRCLE":
                return 2 * math.pi * e.dxf.radius
            if t == "ARC":
                sweep = (e.dxf.end_angle - e.dxf.start_angle) % 360.0
                return math.radians(sweep) * e.dxf.radius
            if t in ("LWPOLYLINE", "POLYLINE", "ELLIPSE", "SPLINE"):
                from ezdxf import path as P
                return sum((b - a).magnitude for a, b in zip(*(lambda v: (v[:-1], v[1:]))(list(P.make_path(e).flattening(0.01)))))
        except Exception:
            return 0.0
        return None

    def walk(ents, depth, parent):
        for e in ents:
            lay = (e.dxf.get("layer", "0") or "0")
            eff = parent if lay == "0" and parent else lay
            if eff.upper() in off or e.dxf.get("invisible", 0):
                continue
            if e.dxftype() == "INSERT" and depth < 16:
                try:
                    walk(e.virtual_entities(), depth + 1, eff)
                except Exception:
                    pass
                continue
            L = length(e)
            if L is not None:
                per[eff] += L
                if depth == 0:
                    per_top[eff] += L
    walk(doc.modelspace(), 0, None)
    return sum(per.values()), sum(per_top.values()), per


def p_takeoff(f):
    dxf = str(common.dxf_for(f))
    tot, top, per = oracle_length(dxf)
    me = cad("measure", f, "--layout", "Model", "--no-rotate")
    cl = me.get("total_linear_length") or 0
    by = {r["layer"]: r.get("total_length") or 0 for r in me.get("by_layer") or []}
    worst = sorted(((abs(by.get(k, 0) - v) / max(v, by.get(k, 0), 1e-9), k, round(v, 1), round(by.get(k, 0), 1)) for k, v in per.items()), reverse=True)[:3]
    return {"f": f, "oracle_total": round(tot, 2), "oracle_top": round(top, 2), "cad_total": cl,
            "rel_vs_total": rel(cl, tot), "rel_vs_top": rel(cl, top), "worst_layers": worst}


PROBES = {"determinism": (p_determinism, dict(n=30, max_kb=1500)), "paginate": (p_paginate, dict(n=40)),
          "formats": (p_formats, dict()), "metamorphic": (p_metamorphic, dict(n=30, max_kb=800)),
          "takeoff": (p_takeoff, dict())}

if __name__ == "__main__":
    name = sys.argv[1]
    fn, sel = PROBES[name]
    if name == "determinism" and os.environ.get("EVAL_SET", "public") == "public":
        sel = {}  # size filters only apply to private sampling, never to the public gate
    files = sample_files(**sel)
    jobs = int(os.environ.get("JOBS", "4"))
    tag = os.environ.get("EVAL_SET", "public")
    with open(OUT / f"{name}_{tag}.jsonl", "w", encoding="utf-8") as fh, cf.ThreadPoolExecutor(jobs) as ex:
        futs = {ex.submit(fn, f): f for f in files}
        for fu in cf.as_completed(futs):
            try:
                r = fu.result(timeout=1200)
            except Exception as e:
                r = {"f": futs[fu], "error": repr(e)[:300]}
            fh.write(json.dumps(r, ensure_ascii=False) + "\n"); fh.flush()
    print("done", name, len(files), file=sys.stderr)
