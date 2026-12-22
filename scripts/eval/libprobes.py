#!/usr/bin/env python3
"""Library-trait probes (eval-only).

  escapes   : scan ANY_TEXT over the whole corpus for leaked control/format codes
  crafted   : hostile / degenerate inputs aimed at known upstream issues
  bigcoord  : translate to survey-grade coordinates (f32 / integer-snap stress)
"""
import collections, concurrent.futures as cf, json, math, os, re, subprocess, sys, tempfile
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import common

B = common.cad_bin()
ROOT = common.OUT
OUT = common.PROBES
TAG = os.environ.get("TAG", "")


sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from saferun import safe_run


def run(args, timeout=60, mem_mb=None):
    return safe_run([B, *args], timeout=timeout, **({"mem_mb": mem_mb} if mem_mb else {}))


# ----------------------------------------------------------------------------- escapes
PATS = {
    "U+ literal": re.compile(r"\\U\+[0-9A-Fa-f]{4}"),
    "M+ literal": re.compile(r"\\M\+[0-9A-Fa-f]{5}"),
    "%% code": re.compile(r"%%[0-9a-zA-Z]"),
    "mtext \\P": re.compile(r"\\P"),
    "mtext fmt": re.compile(r"\\[fFHhCcTtQqWwAaLlOoKkSp][^\\]{0,40};|\{\\"),
    "stacked \\S": re.compile(r"\\S[^;]*;"),
    "replacement char": re.compile("\ufffd"),
    "C0 control": re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]"),
    "mojibake latin1": re.compile(r"[ÃÂ][\x80-\xbf¡-¿]|[À-ÿ]{3,}"),
    "private use": re.compile(r"[\ue000-\uf8ff]"),
}


def p_escapes(f):
    r = run(["query", f, "--type", "ANY_TEXT", "--limit", "100000", "--json"], timeout=120)
    if r["rc"] != 0:
        return {"f": f, "rc": r["rc"]}
    ents = json.loads(r["out"]).get("entities") or []
    hits = collections.defaultdict(list)
    for e in ents:
        t = e.get("text") or ""
        for k, p in PATS.items():
            if p.search(t):
                hits[k].append((e.get("etype"), t[:80]))
    return {"f": f, "n": len(ents), "hits": {k: v[:3] for k, v in hits.items()}, "counts": {k: len(v) for k, v in hits.items()}}


# ----------------------------------------------------------------------------- crafted
HDR = "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n"


def dxf(entities: str, tables: str = "", blocks: str = "") -> str:
    s = HDR
    if tables:
        s += "0\nSECTION\n2\nTABLES\n" + tables + "0\nENDSEC\n"
    if blocks:
        s += "0\nSECTION\n2\nBLOCKS\n" + blocks + "0\nENDSEC\n"
    return s + "0\nSECTION\n2\nENTITIES\n" + entities + "0\nENDSEC\n0\nEOF\n"


def line(x1, y1, x2, y2, layer="0"):
    return f"0\nLINE\n8\n{layer}\n10\n{x1}\n20\n{y1}\n30\n0\n11\n{x2}\n21\n{y2}\n31\n0\n"


def text(x, y, s, h=2.5):
    return f"0\nTEXT\n8\n0\n10\n{x}\n20\n{y}\n30\n0\n40\n{h}\n1\n{s}\n"


def block(name, body):
    return f"0\nBLOCK\n8\n0\n2\n{name}\n70\n0\n10\n0\n20\n0\n30\n0\n3\n{name}\n1\n\n{body}0\nENDBLK\n8\n0\n"


def insert(name, x=0, y=0):
    return f"0\nINSERT\n8\n0\n2\n{name}\n10\n{x}\n20\n{y}\n30\n0\n"


base = line(0, 0, 100, 0) + line(100, 0, 100, 50) + text(10, 10, "BASE")
CASES = {
    "nan_coord": dxf(base + line("nan", 0, 10, 10)),
    "inf_coord": dxf(base + line("inf", 0, 10, 10)),
    "huge_coord_1e308": dxf(base + line(1e308, 0, -1e308, 10)),
    "huge_coord_1e200": dxf(base + line(1e200, 0, 1e200 + 1, 10)),
    "zero_len_line_only": dxf(line(5, 5, 5, 5)),
    "points_only": dxf("0\nPOINT\n8\n0\n10\n1\n20\n1\n30\n0\n0\nPOINT\n8\n0\n10\n50\n20\n20\n30\n0\n"),
    "empty_entities": dxf(""),
    "self_recursive_block": dxf(insert("A"), blocks=block("A", line(0, 0, 1, 1) + insert("A", 1, 1))),
    "mutual_recursive_block": dxf(insert("A"), blocks=block("A", insert("B", 1, 0)) + block("B", insert("A", 0, 1))),
    "deep_nesting_200": dxf(insert("N0"), blocks="".join(block(f"N{i}", line(0, 0, 1, 0) + (insert(f"N{i+1}", 0.1, 0) if i < 199 else "")) for i in range(200))),
    "exp_fanout_4x12": dxf(insert("F0"), blocks="".join(block(f"F{i}", "".join(insert(f"F{i+1}", k, 0) for k in range(4)) if i < 12 else line(0, 0, 1, 0)) for i in range(13))),
    "lwpoly_count_2e9": dxf("0\nLWPOLYLINE\n8\n0\n90\n2000000000\n70\n1\n10\n0\n20\n0\n10\n1\n20\n0\n10\n1\n20\n1\n"),
    "ltype_negative_73": dxf(base, tables="0\nTABLE\n2\nLTYPE\n70\n1\n0\nLTYPE\n2\nBAD\n70\n0\n3\nbad\n72\n65\n73\n-5\n40\n1.0\n0\nENDTAB\n"),
    "dxf_count_bomb": HDR + "0\nSECTION\n2\nOBJECTS\n0\nACDBASSOCNETWORK\n90\n500000000\n0\nENDSEC\n0\nEOF\n",
    "ole_declared_bomb": dxf(base + "0\nOLE2FRAME\n8\n0\n90\n500000000\n"),
    "hatch_selfintersect_bowtie": dxf(base + "0\nHATCH\n8\n0\n10\n0\n20\n0\n30\n0\n2\nSOLID\n70\n1\n71\n0\n91\n1\n92\n2\n72\n0\n73\n1\n93\n4\n10\n0\n20\n0\n10\n10\n20\n10\n10\n10\n20\n0\n10\n0\n20\n10\n97\n0\n75\n0\n76\n1\n98\n0\n"),
    "giant_text_height": dxf(base + text(0, 0, "HUGE", h=1e9)),
    "mtext_10k_lines": dxf(base + "0\nMTEXT\n8\n0\n10\n0\n20\n0\n30\n0\n40\n2.5\n41\n100\n1\n" + ("行" * 50 + "\\P") * 10000 + "\n"),
    "dim_no_block": dxf(base + "0\nDIMENSION\n8\n0\n2\n*D999\n10\n0\n20\n10\n30\n0\n11\n50\n21\n12\n31\n0\n70\n32\n13\n0\n23\n0\n33\n0\n14\n100\n24\n0\n34\n0\n"),
    "truncated_file": dxf(base)[: len(dxf(base)) // 2],
}


CRAFTED_VERBS = ("inspect", "query", "measure", "loops", "render_jpg", "render_pdf", "audit")


def validate_crafted(rows):
    if sorted(row["case"] for row in rows) != sorted(CASES):
        raise AssertionError("missing or duplicate crafted cases")
    missing_rss = 0
    failures = []
    for row in rows:
        for verb in CRAFTED_VERBS:
            info = row.get(verb) or {}
            rc, sec, rss = info.get("rc"), info.get("sec"), info.get("rss")
            valid = type(rc) is int and (
                (rc == 0 and info.get("json") is True)
                or (rc in (1, 2) and bool(info.get("error_code")))
            )
            if row["case"] in {"exp_fanout_4x12", "dxf_count_bomb", "ole_declared_bomb"}:
                valid = valid and rc != 0 and info.get("error_code") == "RESOURCE_LIMIT"
            if row["case"] == "ltype_negative_73":
                valid = valid and rc != 0 and info.get("error_code") == "PARSE_ERROR"
            if not valid or type(sec) not in (int, float) or not 0 <= sec <= 10:
                failures.append(f"{row['case']}/{verb} rc={rc} sec={sec} json={info.get('json')}")
            if "rss" not in info or (rss is not None and (type(rss) is not int or not 0 <= rss <= 1024)):
                failures.append(f"{row['case']}/{verb} invalid RSS {rss}")
            missing_rss += rss is None
    if failures or missing_rss:
        raise AssertionError(f"crafted failures {len(failures)}, RSS unavailable {missing_rss}: {failures[:5]}")
    return missing_rss


def p_crafted():
    rows = []
    with tempfile.TemporaryDirectory() as td:
        for name, content in CASES.items():
            p = os.path.join(td, f"{name}.dxf")
            Path(p).write_text(content, encoding="utf-8")
            row = {"case": name}
            for verb, args in [("inspect", ["inspect", p, "--json"]), ("query", ["query", p, "--limit", "50", "--json"]),
                               ("measure", ["measure", p, "--json"]), ("loops", ["measure", p, "--loops", "--json"]),
                               ("render_jpg", ["render", p, "-o", os.path.join(td, f"{name}.jpg"), "--json"]),
                               ("render_pdf", ["render", p, "-o", os.path.join(td, f"{name}.pdf"), "--json"]),
                               ("audit", ["audit", p, "--json"])]:
                r = run(args, timeout=30, mem_mb=3072)
                ok_json = None
                if r.get("rc") == 0:
                    try:
                        j = json.loads(r["out"])
                        ok_json = common.valid_payload(verb, j)
                        if verb == "inspect":
                            ins = j.get("inspect", {})
                            row["inspect_summary"] = {"vis": ins.get("visible_entities"), "bbox": ins.get("bbox"),
                                                      "depth_trunc": ins.get("depth_truncated_count"), "texts": ins.get("texts_total")}
                        if verb == "measure":
                            row["measure_summary"] = {"len": j.get("total_linear_length"), "area": j.get("total_net_area")}
                    except Exception:
                        ok_json = False
                code = re.search(r"error \[([A-Z0-9_]+)\]", r["err"])
                row[verb] = {"rc": r.get("rc"), "sec": r.get("sec"), "rss": r.get("rss_mb"), "json": ok_json,
                             "error_code": code.group(1) if code else None,
                             "err": (r.get("err") or "")[-160:]}
            rows.append(row)
            print(name, {k: (v["rc"], v["sec"], v["rss"]) for k, v in row.items() if isinstance(v, dict) and "rc" in v}, file=sys.stderr)
    return rows


# ----------------------------------------------------------------------------- bigcoord
def p_bigcoord(f):
    import ezdxf
    from ezdxf.math import Matrix44
    from PIL import Image, ImageChops
    src = str(common.dxf_for(f))
    out = {"f": f}
    with tempfile.TemporaryDirectory() as td:
        def facts(path, tag):
            ins = json.loads(run(["inspect", path, "--layout", "Model", "--no-rotate", "--json"], 120)["out"])["inspect"]
            me = json.loads(run(["measure", path, "--layout", "Model", "--no-rotate", "--json"], 120)["out"])
            lp = run(["measure", path, "--layout", "Model", "--no-rotate", "--loops", "--no-vertices", "--limit", "100000", "--json"], 180)
            lpj = json.loads(lp["out"]) if lp.get("rc") == 0 else {}
            q = json.loads(run(["query", path, "--layout", "Model", "--no-rotate", "--type", "ANY_TEXT", "--limit", "100000", "--json"], 120)["out"])
            jpg = os.path.join(td, f"{tag}.jpg")
            rr = run(["render", path, "--layout", "Model", "--no-rotate", "-o", jpg, "--max-px", "1200", "--json"], 180)
            return {"bbox": ins.get("bbox"), "len": me.get("total_linear_length"), "area": me.get("total_net_area"),
                    "loops_n": len(lpj.get("loops") or []), "loops_area": lpj.get("total_net_area"),
                    "texts": sorted(e.get("text") or "" for e in q.get("entities") or []),
                    "frames": (ins.get("frames") or {}).get("frame_count"), "jpg": jpg if rr.get("rc") == 0 else None,
                    "render_rc": rr.get("rc")}
        base = facts(src, "base")
        for dx, dy, tag in [(38_500_000.0, 3_400_000.0, "cgcs2000"), (5e8, 5e8, "5e8")]:
            doc = ezdxf.readfile(src)
            m = Matrix44.translate(dx, dy, 0)
            bad = 0
            for e in list(doc.modelspace()):
                try:
                    e.transform(m)
                except Exception:
                    bad += 1
            if bad:
                out[tag] = {"skipped_untransformable": bad}
                continue
            p = os.path.join(td, f"{tag}.dxf"); doc.saveas(p)
            t = facts(p, tag)
            rel = lambda a, b: None if a is None or b is None else abs(a - b) / max(abs(a), abs(b), 1e-9)
            c = {"texts_equal": base["texts"] == t["texts"], "len_rel": rel(base["len"], t["len"]),
                 "area_rel": rel(base["area"], t["area"]), "loops_n": (base["loops_n"], t["loops_n"]),
                 "loops_area_rel": rel(base["loops_area"], t["loops_area"]), "frames": (base["frames"], t["frames"]),
                 "render_rc": t["render_rc"]}
            if base["bbox"] and t["bbox"]:
                c["bbox_wh_rel"] = max(rel(base["bbox"]["width"], t["bbox"]["width"]), rel(base["bbox"]["height"], t["bbox"]["height"]))
            if base["jpg"] and t["jpg"]:
                a = Image.open(base["jpg"]).convert("L"); b = Image.open(t["jpg"]).convert("L")
                if a.size != b.size:
                    b = b.resize(a.size)
                diff = ImageChops.difference(a, b)
                hist = diff.histogram()
                c["px_diff_frac"] = round(sum(hist[32:]) / (a.size[0] * a.size[1]), 4)
                ink = lambda im: sum(im.point(lambda v: 255 if v < 200 else 0).histogram()[255:]) / (im.size[0] * im.size[1])
                c["ink"] = (round(ink(a), 4), round(ink(b), 4))
            out[tag] = c
    return out


if __name__ == "__main__":
    name = sys.argv[1]
    if name == "crafted":
        rows = p_crafted()
        with open(OUT / f"crafted{TAG}.jsonl", "w") as fh:
            for r in rows:
                fh.write(json.dumps(r, ensure_ascii=False) + "\n")
        validate_crafted(rows)
        sys.exit(0)
    if name == "escapes":
        files = common.dataset(os.environ.get("EVAL_SET", "public"))
        fn, jobs = p_escapes, 8
    else:
        clean = [json.loads(l) for l in open(OUT / f"metamorphic_{os.environ.get('EVAL_SET', 'public')}.jsonl")]
        files = [r["f"] for r in clean if not any((c or {}).get("untransformable") for c in r.get("checks", {}).values())][:15]
        fn, jobs = p_bigcoord, 3
    with open(OUT / f"{name}{TAG}.jsonl", "w", encoding="utf-8") as fh, cf.ThreadPoolExecutor(jobs) as ex:
        for r in ex.map(fn, files):
            fh.write(json.dumps(r, ensure_ascii=False) + "\n"); fh.flush()
    print("done", name, len(files), file=sys.stderr)
