# -*- coding: utf-8 -*-
"""MCP server exposing cadpeek / maiyulao-cad CAD inspection, query, geometry & rendering tools."""

from __future__ import annotations

import argparse
import json
from pathlib import Path
from typing import Any, Literal

from . import __version__
from .core import (
    annotate_drawing,
    audit_drawing,
    compute_health,
    crop_cad,
    cross_check_schedule,
    diff_drawings,
    doctor,
    export_frames,
    export_pdf,
    export_svg,
    extract_axes,
    extract_loops,
    extract_pmi,
    inspect_cad,
    list_block_instances,
    match_symbol,
    overlay_check,
    query_entities,
    search_cad,
    stats_drawing,
)
from .renderer import _normalize_norm_coords, norm_to_world, world_to_norm

try:
    from mcp.server.mcpserver import Image, MCPServer
except ImportError as exc:  # pragma: no cover - optional [server] extra
    Image = None  # type: ignore[assignment]
    MCPServer = None  # type: ignore[assignment]
    _MCP_IMPORT_ERROR: ImportError | None = exc
else:
    _MCP_IMPORT_ERROR = None


def _require_mcp() -> None:
    if _MCP_IMPORT_ERROR is not None or MCPServer is None or Image is None:
        raise ImportError(
            "MCP server support requires optional [server] dependencies. "
            "Install with: pip install 'maiyulao-cad[server]'"
        ) from _MCP_IMPORT_ERROR


def _coerce_box4(raw: list[float] | str | None, name: str) -> list[float] | None:
    if raw is None or raw == "":
        return None
    if isinstance(raw, str):
        vals = [float(v.strip()) for v in raw.split(",") if v.strip()]
    else:
        vals = [float(v) for v in raw]
    if len(vals) != 4:
        raise ValueError(f"{name} requires 4 numbers")
    return vals


def create_mcp_server() -> Any:
    """Create and configure the cadpeek MCPServer with full v8.0.0 CAD tool parity."""
    _require_mcp()
    mcp = MCPServer(
        name="maiyulao-cad",
        instructions=(
            "Headless pure-Rust CAD (.dwg/.dxf) vision, Scene-IR query, closed-loop & engineering audit tools. "
            "Normalized coordinates use canonical [0..1] top-left origin (legacy 0..1000 inputs also auto-normalize)."
        ),
        version=__version__,
    )

    @mcp.tool()
    def cad_inspect(
        file: str,
        layout: str = "auto",
        auto_rotate: bool = True,
        no_preview: bool = False,
        theme: str = "color",
        grid: bool = False,
        max_px: int = 980,
        ctb: str | None = None,
        font_dirs: list[str] | None = None,
    ):
        """Inspect a .dwg/.dxf drawing, build SQLite R*Tree cache, and return preview image + metadata."""
        payload = inspect_cad(
            file,
            layout=layout,
            auto_rotate=auto_rotate,
            no_preview=no_preview,
            theme=theme,
            max_px=max_px,
            ctb=ctb,
            font_dirs=font_dirs,
            grid=grid,
        )
        meta = {
            **payload,
            "view_bbox": payload["geometry"]["bbox"],
            "norm_coord_convention": "0..1 top-left",
        }
        meta_json = json.dumps(meta, ensure_ascii=False)
        preview_jpg = payload.get("preview_jpg")
        if preview_jpg and Path(preview_jpg).is_file():
            return [Image(path=preview_jpg, format="jpeg"), meta_json]
        return [meta_json]

    @mcp.tool()
    def cad_search(
        file: str,
        pattern: str,
        layout: str = "auto",
        auto_rotate: bool = True,
        context: float = 60.0,
    ) -> str:
        """Search indexed texts, vertical labels, dimensions & tables via regex in milliseconds."""
        res = search_cad(file, pattern, layout=layout, auto_rotate=auto_rotate, context=context)
        return json.dumps(res, ensure_ascii=False)

    @mcp.tool()
    def cad_crop(
        file: str,
        bbox: list[float] | str | None = None,
        norm_bbox: list[float] | str | None = None,
        norm: list[float] | str | None = None,
        out: str | None = None,
        layout: str = "auto",
        auto_rotate: bool = True,
        theme: str = "color",
        grid: bool = False,
        max_px: int = 1200,
        max_kb: int = 150,
        ctb: str | None = None,
        font_dirs: list[str] | None = None,
    ):
        """Render a 100%-fidelity local crop using world bbox or top-left [0..1] norm_bbox/norm."""
        eff_norm_in = _coerce_box4(norm_bbox if norm_bbox is not None else norm, "norm_bbox")
        eff_bbox_in = _coerce_box4(bbox, "bbox")
        info = inspect_cad(
            file, layout=layout, auto_rotate=auto_rotate, no_preview=True, font_dirs=font_dirs
        )
        view_bbox = info["geometry"]["bbox"]
        if eff_norm_in is not None:
            if not view_bbox:
                raise ValueError("Cannot resolve norm_bbox on a drawing with empty bounding box")
            world_bbox = list(norm_to_world(tuple(eff_norm_in), view_bbox))
            eff_norm = list(_normalize_norm_coords(eff_norm_in))
        elif eff_bbox_in is not None:
            world_bbox = eff_bbox_in
            eff_norm = list(world_to_norm(tuple(world_bbox), view_bbox)) if view_bbox else None
        else:
            raise ValueError("Either bbox or norm_bbox must be provided")

        out_path = crop_cad(
            file,
            bbox=eff_bbox_in,
            norm_bbox=eff_norm_in,
            out=out,
            layout=layout,
            auto_rotate=auto_rotate,
            theme=theme,
            max_px=max_px,
            max_kb=max_kb,
            font_dirs=font_dirs,
            ctb=ctb,
            grid=grid,
        )
        meta = {
            "crop_path": str(out_path),
            "world_bbox": world_bbox,
            "norm_bbox": eff_norm,
            "view_bbox": view_bbox,
            "norm_coord_convention": "0..1 top-left",
        }
        meta_json = json.dumps(meta, ensure_ascii=False)
        if out_path.is_file():
            return [Image(path=str(out_path), format="jpeg"), meta_json]
        return meta_json

    @mcp.tool()
    def cad_tables(
        file: str,
        layout: str = "auto",
        auto_rotate: bool = True,
    ) -> str:
        """Extract native ACAD_TABLE and LINE+TEXT grid tables from a CAD drawing."""
        info = inspect_cad(file, layout=layout, auto_rotate=auto_rotate, no_preview=True)
        return json.dumps(
            {
                "source": info["source"],
                "layout": info["active_layout"],
                "grid_tables": info.get("grid_tables", 0),
                "tables": info.get("tables", info.get("acad_tables", [])),
            },
            ensure_ascii=False,
        )

    @mcp.tool()
    def cad_frames(
        file: str,
        layout: str = "auto",
        auto_rotate: bool = True,
        export_dir: str | None = None,
        pdf: str | None = None,
        theme: str = "color",
        max_px: int = 980,
    ) -> str:
        """Detect multi-frame drawing sheets and return their CAD coordinates & title hints."""
        res = export_frames(
            file,
            layout=layout,
            auto_rotate=auto_rotate,
            export_dir=export_dir,
            pdf=pdf,
            theme=theme,
            max_px=max_px,
        )
        return json.dumps(res, ensure_ascii=False)

    @mcp.tool()
    def cad_pdf(
        file: str,
        out: str | None = None,
        layout: str = "auto",
        auto_rotate: bool = True,
        theme: str = "color",
        bbox: list[float] | str | None = None,
        norm_bbox: list[float] | str | None = None,
        ctb: str | None = None,
        grid: bool = False,
    ) -> str:
        """Export searchable vector PDF (single layout or --layout all multi-page PDF)."""
        out_p = export_pdf(
            file,
            out=out,
            layout=layout,
            auto_rotate=auto_rotate,
            theme=theme,
            bbox=_coerce_box4(bbox, "bbox"),
            norm_bbox=_coerce_box4(norm_bbox, "norm_bbox"),
            ctb=ctb,
            coord_grid=grid,
        )
        return json.dumps(
            {"ok": True, "out_path": str(out_p), "size_kb": round(out_p.stat().st_size / 1024.0, 2)},
            ensure_ascii=False,
        )

    @mcp.tool()
    def cad_svg(
        file: str,
        out: str | None = None,
        layout: str = "auto",
        auto_rotate: bool = True,
        theme: str = "color",
        bbox: list[float] | str | None = None,
        norm_bbox: list[float] | str | None = None,
        max_px: int = 1600,
        ctb: str | None = None,
    ) -> str:
        """Export layer-grouped vector SVG from a CAD drawing."""
        res = export_svg(
            file,
            out=out,
            layout=layout,
            auto_rotate=auto_rotate,
            theme=theme,
            bbox=_coerce_box4(bbox, "bbox"),
            norm_bbox=_coerce_box4(norm_bbox, "norm_bbox"),
            max_px=max_px,
            ctb=ctb,
        )
        return json.dumps(res, ensure_ascii=False)

    @mcp.tool()
    def cad_audit(
        file: str,
        layout: str = "auto",
        auto_rotate: bool = True,
        tol_ratio: float = 0.05,
        search_radius: float | None = None,
        gap_tol: float = 0.5,
        layer_filter: str | None = None,
        font_dirs: list[str] | None = None,
    ) -> str:
        """Run dimension override, leader->entity semantic graph, and closed-loop area audit."""
        res = audit_drawing(
            file,
            layout=layout,
            auto_rotate=auto_rotate,
            tol_ratio=tol_ratio,
            search_radius=search_radius,
            gap_tol=gap_tol,
            layer_filter=layer_filter,
            font_dirs=font_dirs,
        )
        return json.dumps(res, ensure_ascii=False)

    @mcp.tool()
    def cad_stats(
        file: str,
        layout: str = "auto",
        auto_rotate: bool = True,
        layer_filter: str | None = None,
        region_bbox: list[float] | None = None,
        csv_dir: str | None = None,
        csv_prefix: str = "stats",
        font_dirs: list[str] | None = None,
    ) -> str:
        """Compute exact block counts, layer lengths/areas, and optionally export UTF-8-SIG CSVs."""
        res = stats_drawing(
            file,
            layout=layout,
            auto_rotate=auto_rotate,
            layer_filter=layer_filter,
            region_bbox=region_bbox,
            csv_dir=csv_dir,
            csv_prefix=csv_prefix,
            font_dirs=font_dirs,
        )
        return json.dumps(res, ensure_ascii=False)

    @mcp.tool()
    def cad_diff(
        file_old: str | None = None,
        file_new: str | None = None,
        file_a: str | None = None,
        file_b: str | None = None,
        layout: str = "auto",
        auto_rotate: bool = True,
        tol: float | None = None,
        auto_align: bool = False,
        ignore_layers: list[str] | None = None,
        out_dxf: str | None = None,
        out_pdf: str | None = None,
        out_jpg: str | None = None,
        max_px: int = 1200,
        max_kb: int = 150,
        font_dirs: list[str] | None = None,
    ):
        """Compare two CAD revisions geometrically/semantically and return redline image + diff JSON."""
        old_p = file_old or file_a
        new_p = file_new or file_b
        if not old_p or not new_p:
            raise ValueError("Both file_old/file_a and file_new/file_b are required")
        res = diff_drawings(
            old_p,
            new_p,
            layout=layout,
            auto_rotate=auto_rotate,
            tol=tol,
            auto_align=auto_align,
            ignore_layers=ignore_layers,
            out_dxf=out_dxf,
            out_pdf=out_pdf,
            out_jpg=out_jpg,
            max_px=max_px,
            max_kb=max_kb,
            font_dirs=font_dirs,
        )
        res_json = json.dumps(res, ensure_ascii=False)
        redline_jpg = res.get("redline_jpg")
        if redline_jpg and Path(redline_jpg).is_file():
            return [Image(path=str(redline_jpg), format="jpeg"), res_json]
        return res_json

    @mcp.tool()
    def cad_query(
        file: str,
        layout: str = "auto",
        auto_rotate: bool = True,
        bbox: list[float] | str | None = None,
        norm_bbox: list[float] | str | None = None,
        layers: list[str] | None = None,
        etypes: list[str] | None = None,
        block_name: str | None = None,
        include_points: bool = False,
        limit: int = 500,
    ) -> str:
        """Query normalized CAD entities by RTree bbox, layers, entity types & block path."""
        res = query_entities(
            file,
            layout=layout,
            auto_rotate=auto_rotate,
            bbox=_coerce_box4(bbox, "bbox"),
            norm_bbox=_coerce_box4(norm_bbox, "norm_bbox"),
            layers=layers,
            etypes=etypes,
            block_name=block_name,
            include_points=include_points,
            limit=limit,
        )
        return json.dumps(res, ensure_ascii=False)

    @mcp.tool()
    def cad_block_instances(
        file: str,
        layout: str = "auto",
        auto_rotate: bool = True,
        block_filter: str | None = None,
        bbox: list[float] | str | None = None,
        norm_bbox: list[float] | str | None = None,
        layer_filter: str | None = None,
        limit: int = 500,
    ) -> str:
        """List expanded block and MINSERT grid instances with ATTRIB metadata and spatial filter."""
        res = list_block_instances(
            file,
            layout=layout,
            auto_rotate=auto_rotate,
            block_filter=block_filter,
            bbox=_coerce_box4(bbox, "bbox"),
            norm_bbox=_coerce_box4(norm_bbox, "norm_bbox"),
            layer_filter=layer_filter,
            limit=limit,
        )
        return json.dumps(res, ensure_ascii=False)

    @mcp.tool()
    def cad_loops(
        file: str,
        layout: str = "auto",
        auto_rotate: bool = True,
        layers: list[str] | None = None,
        bbox: list[float] | str | None = None,
        norm_bbox: list[float] | str | None = None,
        min_area: float = 0.0,
        include_vertices: bool = False,
        limit: int = 200,
    ) -> str:
        """Extract closed polygon loops, exact net union areas, and contained text labels."""
        res = extract_loops(
            file,
            layout=layout,
            auto_rotate=auto_rotate,
            layers=layers,
            bbox=_coerce_box4(bbox, "bbox"),
            norm_bbox=_coerce_box4(norm_bbox, "norm_bbox"),
            min_area=min_area,
            include_vertices=include_vertices,
            limit=limit,
        )
        return json.dumps(res, ensure_ascii=False)

    @mcp.tool()
    def cad_health(
        file: str,
        layout: str = "auto",
        auto_rotate: bool = True,
    ) -> str:
        """Compute objective 0-100 CAD drawing hygiene, structural completeness & AI-readiness score."""
        return json.dumps(compute_health(file, layout=layout, auto_rotate=auto_rotate), ensure_ascii=False)

    @mcp.tool()
    def cad_annotate(
        file: str,
        out: str,
        notes: list[dict[str, Any]] | None = None,
        include_audit: bool = False,
        layer: str | None = None,
        layout: str = "auto",
        auto_rotate: bool = True,
    ) -> str:
        """Write non-destructive UTF-8 DXF review callouts onto a dedicated layer."""
        res = annotate_drawing(
            file,
            out,
            notes=notes,
            include_audit=include_audit,
            layer=layer,
            layout=layout,
            auto_rotate=auto_rotate,
        )
        return json.dumps(res, ensure_ascii=False)

    @mcp.tool()
    def cad_match_symbol(
        file: str,
        sample_bbox: list[float] | str,
        layout: str = "auto",
        auto_rotate: bool = True,
        min_score: float = 0.85,
        allow_scale: bool = False,
        allow_mirror: bool = False,
        layers: list[str] | None = None,
        limit: int = 200,
    ) -> str:
        """Find all rotated/mirrored/scaled copies of an exploded geometric symbol inside sample_bbox."""
        sb = _coerce_box4(sample_bbox, "sample_bbox")
        if sb is None:
            raise ValueError("sample_bbox is required")
        res = match_symbol(
            file,
            sb,
            layout=layout,
            auto_rotate=auto_rotate,
            min_score=min_score,
            allow_scale=allow_scale,
            allow_mirror=allow_mirror,
            layers=layers,
            limit=limit,
        )
        return json.dumps(res, ensure_ascii=False)

    @mcp.tool()
    def cad_axes(
        file: str,
        layout: str = "auto",
        auto_rotate: bool = True,
    ) -> str:
        """[AEC Domain] Extract structural axis grid (1..N, A..Z) and grid intersections."""
        return json.dumps(extract_axes(file, layout=layout, auto_rotate=auto_rotate), ensure_ascii=False)

    @mcp.tool()
    def cad_cross_check(
        file: str,
        layout: str = "auto",
        auto_rotate: bool = True,
    ) -> str:
        """[AEC Domain] Reconcile Door/Window/Equipment schedule tables against plan occurrences."""
        return json.dumps(
            cross_check_schedule(file, layout=layout, auto_rotate=auto_rotate),
            ensure_ascii=False,
        )

    @mcp.tool()
    def cad_overlay_check(
        files: list[str],
        layout: str = "auto",
        auto_rotate: bool = True,
        base_layers: list[str] | None = None,
        other_layers: list[str] | None = None,
        clash_tol: float = 0.0,
        limit: int = 200,
    ) -> str:
        """[AEC Domain] Align 2..N discipline drawings by shared axis grid and detect spatial clashes."""
        res = overlay_check(
            files,
            layout=layout,
            auto_rotate=auto_rotate,
            base_layers=base_layers,
            other_layers=other_layers,
            clash_tol=clash_tol,
            limit=limit,
        )
        return json.dumps(res, ensure_ascii=False)

    @mcp.tool()
    def cad_pmi(
        file: str,
        layout: str = "auto",
        auto_rotate: bool = True,
    ) -> str:
        """[MCAD Domain] Extract GD&T feature control frames, ISO 286 fits, threads, chamfers & roughness."""
        return json.dumps(extract_pmi(file, layout=layout, auto_rotate=auto_rotate), ensure_ascii=False)

    @mcp.tool()
    def cad_doctor() -> str:
        """Check pure-Rust core, SQLite R*Tree support, CJK fonts, cache & optional legacy deps."""
        return json.dumps(doctor(), ensure_ascii=False)

    return mcp


def run_mcp_server(
    transport: Literal["stdio", "sse", "streamable-http"] = "stdio",
    host: str = "127.0.0.1",
    port: int = 8766,
) -> None:
    """Start the cadpeek MCPServer using stdio or streamable-http transport."""
    srv = create_mcp_server()
    if transport == "stdio":
        srv.run(transport="stdio")
    else:
        srv.run(transport=transport, host=host, port=port)


def main(argv: list[str] | None = None) -> None:
    """Console script entry point for `cadpeek-mcp`."""
    ap = argparse.ArgumentParser(prog="cadpeek-mcp", description=f"maiyulao-cad MCP server v{__version__}")
    ap.add_argument("--transport", choices=["stdio", "sse", "streamable-http"], default="stdio")
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=8766)
    args = ap.parse_args(argv)
    run_mcp_server(transport=args.transport, host=args.host, port=args.port)


if __name__ == "__main__":
    main()
