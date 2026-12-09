# -*- coding: utf-8 -*-
"""CLI entry point for cadpeek."""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from collections import Counter
from pathlib import Path
from typing import Any

from . import __version__


def _fast_cached_inspect(
    file: str | Path,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    y_tol: float = 6.5,
) -> dict[str, Any] | None:
    """Zero-heavy-import fast path loading a valid .v4.sqlite inspect payload."""
    from .cache_store import SpatialIndexCache, file_sha256
    from .config import get_cache_dir

    src_p = Path(file).expanduser().resolve()
    if not src_p.is_file() or src_p.stat().st_size == 0:
        return None
    cdir = get_cache_dir()
    sig = file_sha256(src_p)
    cached, db_path = SpatialIndexCache.try_load_cached_inspect(
        cdir, sig, layout, auto_rotate, y_tol
    )
    if cached is None or db_path is None:
        return None
    cached.pop("_cache_opts", None)
    cached["cache_sqlite"] = str(db_path)
    cached["preview_jpg"] = None
    return cached


def _fast_search_cached(
    file: str | Path,
    pattern: str,
    *,
    layout: str = "auto",
    auto_rotate: bool = True,
    pad: float = 80.0,
) -> dict[str, Any] | None:
    """Zero-heavy-import fast path executing regex search against .v4.sqlite."""
    from .cache_store import SpatialIndexCache

    info = _fast_cached_inspect(file, layout=layout, auto_rotate=auto_rotate)
    if info is None:
        return None

    eff_pad = float(pad)
    active_layout, src_str = info["active_layout"], info["source"]
    ly_opt = f' --layout "{active_layout}"' if active_layout != "Model" else ""
    mk_cmd = lambda x0, y0, x1, y1: f'cadpeek crop "{src_str}"{ly_opt} --bbox={x0:.1f},{y0:.1f},{x1:.1f},{y1:.1f}'

    text_hits = [
        {
            **h,
            "type": h.get("etype", "TEXT"),
            "crop_cmd": mk_cmd(h["x"] - eff_pad, h["y"] - eff_pad, h["x"] + eff_pad, h["y"] + eff_pad),
        }
        for h in SpatialIndexCache.search_texts(Path(info["cache_sqlite"]), pattern)
    ]
    pat = re.compile(pattern, re.IGNORECASE)
    vertical_hits = [v for v in info.get("vertical_labels", []) if pat.search(v.get("text", ""))]
    dim_hits = [d for d in info.get("dimensions", []) if pat.search(d.get("shown", ""))]
    table_hits = [tb for tb in info.get("tables", []) if any(pat.search(r) for r in tb.get("rows", []))]

    first_cmd: str | None = (
        text_hits[0]["crop_cmd"] if text_hits else
        mk_cmd(vertical_hits[0]["x"] - eff_pad, vertical_hits[0]["y_bot"] - eff_pad, vertical_hits[0]["x"] + eff_pad, vertical_hits[0]["y_top"] + eff_pad) if vertical_hits else
        mk_cmd(*(v + d for v, d in zip(table_hits[0]["bbox"], (-eff_pad, -eff_pad, eff_pad, eff_pad)))) if table_hits else None
    )
    return {
        "source": src_str,
        "layout": active_layout,
        "pattern": pattern,
        "pad": eff_pad,
        "context": eff_pad,
        "text_hits": text_hits,
        "vertical_hits": vertical_hits,
        "dim_hits": dim_hits,
        "table_hits": table_hits,
        "crop_cmd": first_cmd,
    }


def _parse_font_dirs(raw_dirs: list[str] | None) -> list[Path] | None:
    return [Path(d) for d in raw_dirs] if raw_dirs else None


def _parse_box4(raw: str, flag_name: str) -> list[float]:
    parts = [float(v.strip()) for v in raw.split(",") if v.strip()]
    if len(parts) != 4:
        raise SystemExit(f"{flag_name} requires 4 numbers: x0,y0,x1,y1")
    return parts


def cmd_inspect(args):
    payload = None
    if args.no_preview and not args.no_index:
        payload = _fast_cached_inspect(
            args.file,
            layout=args.layout,
            auto_rotate=not args.no_auto_rotate,
            y_tol=args.y_tol,
        )
    if payload is None:
        from .core import inspect_cad

        payload = inspect_cad(
            args.file,
            layout=args.layout,
            auto_rotate=not args.no_auto_rotate,
            preview=args.preview,
            no_preview=args.no_preview,
            theme=args.theme,
            engine=args.engine,
            full_hatch=args.full_hatch,
            y_tol=args.y_tol,
            max_px=args.max_px,
            use_cache=not args.no_index,
            font_dirs=_parse_font_dirs(args.font_dirs),
            ctb=args.ctb,
            grid=args.grid,
        )
    if args.json:
        print(json.dumps(payload, ensure_ascii=False, indent=2))
        return

    src = Path(payload["source"])
    geom = payload["geometry"]
    ucs_deg = payload["ucs_rotation_straightened_deg"]
    preview_path = Path(payload["preview_jpg"]) if payload["preview_jpg"] else None

    print(f"=== CADPEEK v{__version__} INSPECT: {src.name} ===")
    print(f"Source  : {src}")
    print(f"Layout  : {geom['active_layout']}  (all layouts: {[(l['name'], l['entities']) for l in geom['layouts']]})")
    if abs(ucs_deg) > 1.0:
        print(f"UCS Fix : Auto-straightened rotated sheet by {-ucs_deg:+.1f}° (original $UCSXDIR={ucs_deg:.1f}°)")
    print(f"BBox    : {geom['bbox']}  (visible: {geom['visible_entities']}, hidden/off skipped: {geom['hidden_entities_skipped']})")
    print(f"Entities: {geom['entity_counts']}")
    if preview_path and preview_path.exists():
        print(f"Preview : {preview_path} ({preview_path.stat().st_size / 1024:.1f} KB, theme={args.theme}, engine={args.engine})")

    if payload["rich_other_layouts"]:
        print("\n[!] Rich Other Layouts Detected (PaperSpace / Multi-Sheet):")
        for l in payload["rich_other_layouts"]:
            print(f"  Layout='{l['name']}' (entities={l['entities']}, annotations={l['annotations']}) -> cadpeek inspect \"{src}\" --layout \"{l['name']}\"")

    if payload["warnings"]:
        print("\n[!] Embedded / Special Objects Notice:")
        for k, v in payload["warnings"].items():
            print(f"  {k}: {v}")

    frames = payload["frames_detected"]
    if len(frames) >= 2:
        print(f"\n[Multi-Frame Sheet Detected: {len(frames)} frames -> run `cadpeek frames \"{src}\"` to split]")
        for f in frames[:10]:
            print(f"  Frame #{f['index']}: bbox={f['xmin']},{f['ymin']},{f['xmax']},{f['ymax']} ({f['text_count']} texts) | {f['title_hint']}")

    if geom["layer_legend"]:
        print("\n[Color & Layer Legend (Visible Layers)]")
        for lg in geom["layer_legend"][:10]:
            samps = ", ".join(lg["sample_texts"]) if lg["sample_texts"] else "-"
            print(f"  Layer={lg['layer']:<22} Color={lg['color']:<14} N={lg['entities']:<6} Samples: {samps}")

    if geom["concentric_circle_groups"]:
        print("\n[Concentric Circles]")
        for g in geom["concentric_circle_groups"]:
            print(f"  center={g['center']}, radii(CAD)={g['radii_cad']}")
    if geom["ring_block_counts"]:
        print("\n[Ring Block Counts (Exact CAD Geometry)]")
        for rb in geom["ring_block_counts"]:
            print(f"  block='{rb['block']}' center={rb['center']} rings={rb['rings']} TOTAL={rb['total']}")

    tables = payload.get("tables", payload["acad_tables"])
    if tables:
        print(f"\n[Tables Structured Extraction ({len(tables)} total, grid={payload.get('grid_tables', 0)})]")
        for ti, tb in enumerate(tables, 1):
            print(f"  -- Table #{ti} ({tb.get('source', 'acad_table')}, layer={tb['layer']}, {tb['cell_count']} cells, bbox={tb['bbox']}) --")
            for rline in tb["rows"][:30]:
                print(f"    | {rline} |")

    vlabels = payload["vertical_labels"]
    if vlabels:
        print(f"\n[Stitched Vertical CJK Labels ({len(vlabels)})]")
        print("  " + " | ".join(f"{v['text']} @(X={v['x']:.0f})" for v in vlabels[:20]))

    dims = payload["dimensions"]
    if dims:
        uniq_dims = Counter(d["shown"] for d in dims).most_common(20)
        print(f"\n[Dimensions ({payload['dimension_count']} total, top values)]")
        print("  " + " | ".join(f"{k} (×{v})" for k, v in uniq_dims))

    rows = payload["text_rows"]
    print(f"\n[Decoded Text Rows ({len(rows)} rows, {payload['text_count']} visible texts incl. MULTILEADER & ACAD_TABLE)]")
    for r in rows[: args.max_rows]:
        print(f"  Y={r['y']:8.1f} X=[{r['x_min']:7.1f}..{r['x_max']:7.1f}] | {r['line']}")
    if len(rows) > args.max_rows:
        print(f"  ... ({len(rows) - args.max_rows} more rows; use --max-rows or --json)")


def cmd_search(args):
    res = _fast_search_cached(
        args.file,
        args.pattern,
        layout=args.layout,
        auto_rotate=not args.no_auto_rotate,
        pad=args.pad,
    )
    if res is None:
        from .core import search_cad

        res = search_cad(
            args.file,
            args.pattern,
            layout=args.layout,
            auto_rotate=not args.no_auto_rotate,
            pad=args.pad,
        )
    if args.json:
        print(json.dumps(res, ensure_ascii=False, indent=2))
        return
    from .text import aci_label

    src = Path(res["source"])
    hits, vhits, dim_hits = res["text_hits"], res["vertical_hits"], res["dim_hits"]
    thits = res.get("table_hits", [])
    print(f"Matches for /{args.pattern}/ in {src.name} [layout={res['layout']}]: {len(hits)} texts, {len(vhits)} vertical labels, {len(dim_hits)} dimensions, {len(thits)} tables")
    pad = args.pad
    ly_opt = f' --layout "{res["layout"]}"' if res["layout"] != "Model" else ""
    for h in hits[:40]:
        x, y = h["x"], h["y"]
        bbox = f"{x - pad:.1f},{y - pad:.1f},{x + pad:.1f},{y + pad:.1f}"
        print(f"  [{h['type']}|{aci_label(h['aci'])}] (X={x:8.1f}, Y={y:8.1f}) {h['text']}")
        print(f"    -> crop: cadpeek crop \"{src}\"{ly_opt} --bbox={bbox}")
    for v in vhits[:15]:
        x, y = v["x"], (v["y_top"] + v["y_bot"]) / 2
        bbox = f"{x - pad:.1f},{v['y_bot'] - pad:.1f},{x + pad:.1f},{v['y_top'] + pad:.1f}"
        print(f"  [VERTICAL] (X={x:8.1f}, Y={y:8.1f}) {v['text']}")
        print(f"    -> crop: cadpeek crop \"{src}\"{ly_opt} --bbox={bbox}")
    for d in dim_hits[:20]:
        print(f"  [DIM|{aci_label(d['aci'])}] (X={d['x']:8.1f}, Y={d['y']:8.1f}) shown={d['shown']} (cad_meas={d['measured_cad']})")


def cmd_crop(args):
    from .core import crop_cad

    bbox = _parse_box4(args.bbox, "--bbox") if args.bbox else None
    norm_bbox = _parse_box4(args.norm, "--norm") if args.norm else None
    out = crop_cad(
        args.file,
        bbox=bbox,
        norm_bbox=norm_bbox,
        out=args.out,
        layout=args.layout,
        auto_rotate=not args.no_auto_rotate,
        theme=args.theme,
        engine=args.engine,
        full_hatch=args.full_hatch,
        max_px=args.max_px,
        font_dirs=_parse_font_dirs(args.font_dirs),
        ctb=args.ctb,
        grid=args.grid,
    )
    print(f"Saved crop -> {out} ({out.stat().st_size / 1024:.1f} KB, theme={args.theme})")


def cmd_frames(args):
    from .core import export_frames

    res = export_frames(
        args.file,
        layout=args.layout,
        auto_rotate=not args.no_auto_rotate,
        export_dir=args.export_dir,
        pdf=args.pdf,
        theme=args.theme,
        max_px=args.max_px,
        font_dirs=_parse_font_dirs(args.font_dirs),
        ctb=args.ctb,
    )
    if args.json:
        print(json.dumps(res, ensure_ascii=False, indent=2))
        return
    src = Path(res["source"])
    frames = res["frames"]
    print(f"=== CADPEEK FRAMES: {src.name} [layout={res['layout']}] -> {len(frames)} frame(s) ===")
    for f in frames:
        print(f"  #{f['index']:2d} | bbox={f['xmin']},{f['ymin']},{f['xmax']},{f['ymax']} | texts={f['text_count']:<4} | {f['title_hint']}")
    for jpg in res["exported_jpgs"]:
        p = Path(jpg)
        print(f"  Exported JPG -> {p} ({p.stat().st_size / 1024:.1f} KB)")
    if res["exported_pdf"]:
        p = Path(res["exported_pdf"])
        print(f"Exported multi-page PDF ({len(frames)} pages) -> {p} ({p.stat().st_size / 1024:.1f} KB)")


def cmd_pdf(args):
    from .core import export_pdf

    out = export_pdf(
        args.file,
        out=args.out,
        layout=args.layout,
        auto_rotate=not args.no_auto_rotate,
        theme=args.theme,
        engine=args.engine,
        full_hatch=args.full_hatch,
        use_cache=args.use_cache,
        font_dirs=_parse_font_dirs(args.font_dirs),
        ctb=args.ctb,
    )
    print(str(out))


def _crop_hint(src_str: str, layout: str, x0: float, y0: float, x1: float, y1: float) -> str:
    ly_opt = f' --layout "{layout}"' if layout != "Model" else ""
    return f'cadpeek crop "{src_str}"{ly_opt} --bbox={x0:.1f},{y0:.1f},{x1:.1f},{y1:.1f}'


def cmd_audit(args):
    from .core import audit_drawing

    res = audit_drawing(
        args.file,
        layout=args.layout,
        auto_rotate=not args.no_auto_rotate,
        tol_ratio=args.tol_ratio,
        gap_tol=args.gap_tol,
        layer_filter=args.layer_filter,
        font_dirs=_parse_font_dirs(args.font_dirs),
    )
    if args.json:
        print(json.dumps(res, ensure_ascii=False, indent=2))
        return

    src_str, layout_name = res["source"], res["layout"]
    dims = res["dimensions"]
    sg = res["semantic_graph"]
    loops = res["closed_loops"]

    print(f"=== CADPEEK v{__version__} AUDIT: {Path(src_str).name} [layout={layout_name}] ===")
    print(f"[Dimensions] checked={dims['checked_count']} | inferred_scale=1:{dims['inferred_scale']} | overrides={dims['manual_override_count']} | suspects={dims['suspect_count']}")
    if dims["scale_clusters"]:
        print("  Scale clusters: " + ", ".join(f"1:{c['scale']} (n={c['count']})" for c in dims["scale_clusters"]))
    for s in dims["suspects"][:20]:
        pad = 80.0
        hint = _crop_hint(src_str, layout_name, s["x"] - pad, s["y"] - pad, s["x"] + pad, s["y"] + pad)
        print(f"  [{s['severity'].upper()}] handle={s['handle']} shown={s['shown']} vs expected={s['expected_val']} (dev={s['deviation_pct']}%, override={s['is_manual_override']}) -> {hint}")

    gs = sg["graph_stats"]
    print(f"\n[Semantic Graph] nodes={gs['nodes']} edges={gs['edges']} components={gs['connected_components']} bindings={len(sg['leader_bindings'])}")
    for lb in sg["leader_bindings"][:15]:
        print(f"  {lb['type']} '{lb['text']}' -> {lb['target_type']} ({lb['target_layer']}, dist={lb['distance']})")

    print(f"\n[Closed Loops] loops={loops['loop_count']} mismatches={loops['mismatch_count']} truncated={loops.get('truncated', False)}")
    for lp in loops["loops"][:15]:
        print(f"  #{lp['loop_id']} layer={lp['layer']} area_cad={lp['area_cad']} perim={lp['perimeter_cad']} labels={lp.get('enclosed_labels', [])[:3]}")
    for chk in loops["area_cross_checks"][:15]:
        print(f"  [AREA {chk['status'].upper()}] loop#{chk['loop_id']} {chk.get('source')} claimed={chk.get('claimed_m2')} m2 vs calc={chk.get('computed_m2')} m2 (scale={chk.get('unit_scale')}, dev={chk.get('deviation_pct')}%)")


def cmd_stats(args):
    from .core import stats_drawing

    region_bbox = _parse_box4(args.bbox, "--bbox") if args.bbox else None
    res = stats_drawing(
        args.file,
        layout=args.layout,
        auto_rotate=not args.no_auto_rotate,
        layer_filter=args.layer_filter,
        region_bbox=region_bbox,
        csv_dir=args.csv_dir,
        csv_prefix=args.csv_prefix,
        font_dirs=_parse_font_dirs(args.font_dirs),
    )
    if args.json:
        print(json.dumps(res, ensure_ascii=False, indent=2))
        return

    sm = res["summary"]
    print(f"=== CADPEEK v{__version__} STATS: {Path(res['source']).name} [layout={res['layout']}] ===")
    print(f"Entities={sm['total_visible_entities']} | Blocks={sm['total_unique_blocks']} ({sm['total_inserts']} inserts) | TotalLen={sm['total_linear_length']} | TotalArea={sm['total_closed_area']}")

    by_block = res["blocks"]["by_block"]
    if by_block:
        print("\n[Block Summary]")
        for b in by_block[:25]:
            print(f"  {b['block']:<24} count={b['count']:<6} dyn={b['dynamic_count']:<4} layers={b['layers']}")

    by_layer = res["by_layer"]
    if by_layer:
        print("\n[Layer Lengths & Closed Areas]")
        for ly in by_layer[:25]:
            print(f"  {ly['layer']:<24} N={ly['entity_count']:<6} len={ly['total_length']:<12} area={ly['closed_area']}")

    if sm.get("ring_holes_summary"):
        print("\n[Ring Hole Counts]")
        for rh in sm["ring_holes_summary"]:
            print(f"  block={rh['block']} center={rh['center']} rings={rh['rings']} total={rh['total']}")

    if res.get("csv_files"):
        print(f"\n[CSV Exported] blocks={res['csv_files']['blocks_csv']} | layers={res['csv_files']['layers_csv']}")


def cmd_diff(args):
    from .core import diff_drawings

    res = diff_drawings(
        args.file_old,
        args.file_new,
        layout=args.layout,
        auto_rotate=not args.no_auto_rotate,
        tol=args.tol,
        ignore_layers=set(args.ignore_layers) if args.ignore_layers else None,
        out_dxf=args.out_dxf,
        out_pdf=args.out_pdf,
        out_jpg=args.out_jpg,
        font_dirs=_parse_font_dirs(args.font_dirs),
    )
    if args.json:
        print(json.dumps(res, ensure_ascii=False, indent=2))
        return

    cnt = res["counts"]
    print(f"=== CADPEEK v{__version__} DIFF: {Path(res['source_old']).name} -> {Path(res['source_new']).name} ===")
    print(f"Summary : unchanged={cnt['unchanged']} | modified={cnt['modified']} | added={cnt['added']} | removed={cnt['removed']}")
    tdiffs = res.get("table_diffs") or {}
    mod_tbls = tdiffs.get("modified_tables", [])
    add_tbls = tdiffs.get("added_tables", [])
    rem_tbls = tdiffs.get("removed_tables", [])
    if mod_tbls or add_tbls or rem_tbls:
        print(f"\n[Table Diffs] unchanged={tdiffs.get('matched_unchanged', 0)} modified={len(mod_tbls)} added={len(add_tbls)} removed={len(rem_tbls)}")
        for mt in mod_tbls[:10]:
            print(f"  Modified table ({mt.get('source')}, layer={mt.get('layer')}): {len(mt.get('changed_cells', []))} cell(s), +{len(mt.get('added_rows', []))} -{len(mt.get('removed_rows', []))} rows")
    bchanged = (res.get("block_deltas") or {}).get("changed", [])
    if bchanged:
        print("\n[Block Deltas]")
        for delta in bchanged:
            print(f"  {delta['block']}: {delta['old']} -> {delta['new']} (delta={delta['delta']:+d})")
    if res.get("change_clusters"):
        print(f"\n[Change Clusters ({len(res['change_clusters'])})]")
        for idx, cl in enumerate(res["change_clusters"][:20], 1):
            bb = cl.get("bbox")
            hint = _crop_hint(res["source_new"], res["layout_new"], bb[0] - 20, bb[1] - 20, bb[2] + 20, bb[3] + 20) if bb else ""
            print(f"  Cluster #{idx} {cl.get('summary', '')} bbox={bb} -> {hint}")
    if res.get("redline_dxf"):
        print(f"Redline DXF : {res['redline_dxf']}")
    if res.get("redline_pdf"):
        print(f"Redline PDF : {res['redline_pdf']}")
    if res.get("redline_jpg"):
        print(f"Redline JPG : {res['redline_jpg']}")


def cmd_doctor(args):
    from .core import doctor

    info = doctor()
    if args.json:
        print(json.dumps(info, ensure_ascii=False, indent=2))
    else:
        status = "OK (Ready for production)" if info["ok"] else "INCOMPLETE (See missing items below)"
        print(f"=== CADPEEK v{__version__} DOCTOR: {status} ===")
        print(f"Python       : {info['python']} ({info['python_executable']})")
        print(f"Dependencies : {info['dependencies']}")
        print(f"SQLite RTree : {info['sqlite_rtree']}")
        print(f"ODA Binary   : {info['oda_binary'] or 'MISSING -> set CADPEEK_ODA_BIN or run install.sh'}")
        print(f"xvfb-run     : {info['xvfb_run'] or 'MISSING -> install xvfb'}")
        print(f"CJK Fonts    : {info['cjk_fonts'] or 'MISSING -> install fonts-noto-cjk'}")
        print(f"Font Dirs    : {info['font_dirs']}")
        print(f"Cache Dir    : {info['cache_dir']} (writable={info['cache_writable']})")
    sys.exit(0 if info["ok"] else 1)


def cmd_mcp(args):
    from .mcp_server import run_mcp_server

    run_mcp_server(transport=args.transport, host=args.host, port=args.port)


def cmd_serve(args):
    try:
        import uvicorn
    except ImportError as exc:
        raise RuntimeError(
            "HTTP server mode requires uvicorn/fastapi. Install with: pip install 'cadpeek[server]'"
        ) from exc
    os.environ["CADPEEK_WORKERS"] = str(args.workers)
    uvicorn.run(
        "cadpeek.server:create_app",
        factory=True,
        host=args.host,
        port=args.port,
        workers=args.workers,
    )


def _normalize_cli_argv(argv: list[str] | None) -> list[str]:
    """Attach negative-leading --bbox/--norm values via '=' so argparse never treats them as flags."""
    raw = list(sys.argv[1:] if argv is None else argv)
    out: list[str] = []
    i = 0
    while i < len(raw):
        tok = raw[i]
        if tok in ("--bbox", "--norm") and i + 1 < len(raw) and raw[i + 1].startswith("-") and not raw[i + 1].startswith("--"):
            out.append(f"{tok}={raw[i + 1]}")
            i += 2
            continue
        out.append(tok)
        i += 1
    return out


def main(argv: list[str] | None = None):
    ap = argparse.ArgumentParser(prog="cadpeek", description=f"CAD (.dwg/.dxf) vision & extraction CLI v{__version__}")
    ap.add_argument("--version", action="version", version=f"cadpeek {__version__}")
    ap.add_argument("-v", "--verbose", action="store_true", help="Emit per-stage pipeline timing & RSS logs to stderr")
    ap.add_argument("--trace-log", default=None, help="Append structured JSONL stage trace events to this file")
    sub = ap.add_subparsers(dest="cmd", required=True)

    def add_common(p):
        p.add_argument("file", help="Path to .dwg or .dxf")
        p.add_argument("--layout", default="auto", help="Layout name (default: auto; 'Model', exact name, or 'all' for pdf)")
        p.add_argument("--no-auto-rotate", action="store_true", help="Disable automatic $UCSXDIR sheet straightening")

    def add_render_opts(p):
        p.add_argument("--font-dir", action="append", dest="font_dirs", default=None, help="Extra font directory for SHX/TTF resolution (repeatable)")
        p.add_argument("--ctb", default=None, help="Path or name of AutoCAD .ctb plot style table")

    p_ins = sub.add_parser("inspect", help="Inspect CAD structure, color/layer legend, tables, dims, text & preview JPEG")
    add_common(p_ins)
    add_render_opts(p_ins)
    p_ins.add_argument("--json", action="store_true", help="Output structured JSON")
    p_ins.add_argument("--preview", help="Custom JPEG preview output path")
    p_ins.add_argument("--no-preview", action="store_true", help="Skip JPEG preview rendering")
    p_ins.add_argument("--theme", choices=["color", "dark", "bw"], default="color")
    p_ins.add_argument("--engine", choices=["auto", "rust", "pymupdf", "mpl"], default="auto")
    p_ins.add_argument("--full-hatch", action="store_true", help="Force full hatch rendering even on >60k entity mega drawings")
    p_ins.add_argument("--y-tol", type=float, default=6.5, help="Row clustering Y tolerance in CAD units")
    p_ins.add_argument("--max-rows", type=int, default=80, help="Max text rows to print")
    p_ins.add_argument("--max-px", type=int, default=980, help="Max long edge pixels for preview JPEG")
    p_ins.add_argument("--grid", action="store_true", help="Overlay CAD coordinate ruler grid on preview JPEG")
    p_ins.add_argument("--no-index", action="store_true", help="Bypass cached .v4.sqlite index and re-parse DXF")
    p_ins.set_defaults(func=cmd_inspect)

    p_s = sub.add_parser("search", help="Search decoded text, tables, vertical labels & dims and get crop coordinates")
    add_common(p_s)
    p_s.add_argument("pattern", help="Regex or substring to match")
    p_s.add_argument("--pad", type=float, default=80.0, help="Suggested crop padding in CAD units")
    p_s.add_argument("--json", action="store_true")
    p_s.set_defaults(func=cmd_search)

    p_c = sub.add_parser("crop", help="Render high-res local JPEG crop around CAD world or 0..1000 norm coordinates")
    add_common(p_c)
    add_render_opts(p_c)
    crop_box_grp = p_c.add_mutually_exclusive_group(required=True)
    crop_box_grp.add_argument("--bbox", help="xmin,ymin,xmax,ymax in CAD units")
    crop_box_grp.add_argument("--norm", help="x0,y0,x1,y1 in top-left 0..1000 normalized view coordinates")
    p_c.add_argument("-o", "--out", help="Output JPEG path")
    p_c.add_argument("--theme", choices=["color", "dark", "bw"], default="color")
    p_c.add_argument("--engine", choices=["auto", "rust", "pymupdf", "mpl"], default="auto")
    p_c.add_argument("--full-hatch", action="store_true")
    p_c.add_argument("--max-px", type=int, default=980)
    p_c.add_argument("--grid", action="store_true", help="Overlay CAD coordinate ruler grid on cropped JPEG")
    p_c.set_defaults(func=cmd_crop)

    p_f = sub.add_parser("frames", help="Auto-detect multi-frame sheets and optionally split into JPEGs / multi-page PDF")
    add_common(p_f)
    add_render_opts(p_f)
    p_f.add_argument("--json", action="store_true")
    p_f.add_argument("--export-dir", help="Export each detected frame as a compressed JPEG into this directory")
    p_f.add_argument("--pdf", help="Export all detected frames as a multi-page vector PDF")
    p_f.add_argument("--theme", choices=["color", "dark", "bw"], default="color")
    p_f.add_argument("--max-px", type=int, default=980)
    p_f.set_defaults(func=cmd_frames)

    p_p = sub.add_parser("pdf", help="Export crisp vector PDF (supports --layout all for multi-sheet multi-page PDF)")
    add_common(p_p)
    add_render_opts(p_p)
    p_p.add_argument("-o", "--out", help="Output PDF path")
    p_p.add_argument("--theme", choices=["color", "dark", "bw"], default="color")
    p_p.add_argument("--engine", choices=["pymupdf", "mpl"], default="pymupdf")
    p_p.add_argument("--full-hatch", action="store_true")
    p_p.add_argument("--use-cache", action="store_true")
    p_p.set_defaults(func=cmd_pdf)

    p_au = sub.add_parser("audit", help="Audit dimensions, leader->entity semantic graph, and closed-loop areas")
    add_common(p_au)
    p_au.add_argument("--tol-ratio", type=float, default=0.05, help="Relative tolerance for scale/override detection")
    p_au.add_argument("--gap-tol", type=float, default=0.5, help="Endpoint gap stitching tolerance in CAD units")
    p_au.add_argument("--layer", dest="layer_filter", default=None, help="Filter closed-loop check to a specific layer")
    p_au.add_argument("--font-dir", action="append", dest="font_dirs", default=None, help="Extra font directory (repeatable)")
    p_au.add_argument("--json", action="store_true", help="Output structured JSON")
    p_au.set_defaults(func=cmd_audit)

    p_st = sub.add_parser("stats", help="Compute exact block counts, layer lengths/areas & optional CSV export")
    add_common(p_st)
    p_st.add_argument("--layer", dest="layer_filter", default=None, help="Filter statistics to a specific layer")
    p_st.add_argument("--bbox", default=None, help="xmin,ymin,xmax,ymax filter region in CAD units")
    p_st.add_argument("--csv-dir", default=None, help="Export UTF-8-SIG blocks & layers CSVs into this directory")
    p_st.add_argument("--csv-prefix", default="stats", help="CSV filename prefix (default: stats)")
    p_st.add_argument("--font-dir", action="append", dest="font_dirs", default=None, help="Extra font directory (repeatable)")
    p_st.add_argument("--json", action="store_true", help="Output structured JSON")
    p_st.set_defaults(func=cmd_stats)

    p_df = sub.add_parser("diff", help="Compare two CAD revisions geometrically/semantically and emit redline PDF/JPG")
    p_df.add_argument("file_old", help="Path to baseline (old) .dwg or .dxf")
    p_df.add_argument("file_new", help="Path to revised (new) .dwg or .dxf")
    p_df.add_argument("--layout", default="auto", help="Layout name (default: auto)")
    p_df.add_argument("--no-auto-rotate", action="store_true", help="Disable automatic $UCSXDIR sheet straightening")
    p_df.add_argument("--tol", type=float, default=None, help="Geometric matching tolerance in CAD units")
    p_df.add_argument("--ignore-layer", action="append", dest="ignore_layers", default=None, help="Ignore layer during diff (repeatable)")
    p_df.add_argument("--dxf", dest="out_dxf", default=None, help="Output 5-layer revcloud redline DXF path")
    p_df.add_argument("--pdf", dest="out_pdf", default=None, help="Output OCG redline PDF path")
    p_df.add_argument("--preview", "--jpg", dest="out_jpg", default=None, help="Output redline overview JPEG path")
    p_df.add_argument("--font-dir", action="append", dest="font_dirs", default=None, help="Extra font directory (repeatable)")
    p_df.add_argument("--json", action="store_true", help="Output structured JSON")
    p_df.set_defaults(func=cmd_diff)

    p_d = sub.add_parser("doctor", help="Verify Python deps, SQLite R*Tree, ODAFileConverter, xvfb, CJK fonts & cache")
    p_d.add_argument("--json", action="store_true")
    p_d.set_defaults(func=cmd_doctor)

    p_m = sub.add_parser("mcp", help="Run cadpeek MCPServer (stdio or streamable-http)")
    p_m.add_argument("--transport", choices=["stdio", "streamable-http"], default="stdio")
    p_m.add_argument("--host", default="127.0.0.1")
    p_m.add_argument("--port", type=int, default=8766)
    p_m.set_defaults(func=cmd_mcp)

    p_sv = sub.add_parser("serve", help="Run process-isolated FastAPI HTTP server")
    p_sv.add_argument("--host", default="127.0.0.1")
    p_sv.add_argument("--port", type=int, default=8765)
    p_sv.add_argument("--workers", type=int, default=2)
    p_sv.set_defaults(func=cmd_serve)

    args = ap.parse_args(_normalize_cli_argv(argv))
    if getattr(args, "verbose", False) or getattr(args, "trace_log", None):
        from .telemetry import configure_logging

        configure_logging(
            level="INFO" if getattr(args, "verbose", False) else None,
            trace_file=getattr(args, "trace_log", None),
        )
    try:
        args.func(args)
    except (FileNotFoundError, ValueError, RuntimeError) as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        sys.exit(2)


if __name__ == "__main__":
    main()
