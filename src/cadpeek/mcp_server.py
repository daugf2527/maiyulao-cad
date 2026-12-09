# -*- coding: utf-8 -*-
"""MCP server exposing cadpeek CAD inspection, search, normalized cropping, tables & frames."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any, Literal

from . import __version__
from .core import (
    audit_drawing,
    crop_cad,
    diff_drawings,
    doctor,
    export_frames,
    inspect_cad,
    search_cad,
    stats_drawing,
)
from .renderer import norm_to_world, world_to_norm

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
            "Install with: pip install 'cadpeek[server]'"
        ) from _MCP_IMPORT_ERROR


def create_mcp_server() -> Any:
    """Create and configure the cadpeek MCPServer with all CAD inspection/crop tools."""
    _require_mcp()
    mcp = MCPServer(
        name="cadpeek",
        instructions=(
            "Headless CAD (.dwg/.dxf) vision, R*Tree search, and high-fidelity local cropping tools. "
            "Normalized coordinates use 0..1000 top-left origin matching VLM visual boxes."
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
            "norm_coord_convention": "0..1000 top-left",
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
        bbox: list[float] | None = None,
        norm_bbox: list[float] | None = None,
        layout: str = "auto",
        auto_rotate: bool = True,
        theme: str = "color",
        grid: bool = False,
        max_px: int = 1200,
        max_kb: int = 150,
        ctb: str | None = None,
        font_dirs: list[str] | None = None,
    ):
        """Render a 100%-fidelity local crop using world bbox or top-left 0..1000 norm_bbox."""
        info = inspect_cad(
            file, layout=layout, auto_rotate=auto_rotate, no_preview=True, font_dirs=font_dirs
        )
        view_bbox = info["geometry"]["bbox"]
        if norm_bbox is not None:
            if not view_bbox:
                raise ValueError("Cannot resolve norm_bbox on a drawing with empty bounding box")
            world_bbox = list(norm_to_world(tuple(float(v) for v in norm_bbox), view_bbox))
            eff_norm = [float(v) for v in norm_bbox]
        elif bbox is not None:
            world_bbox = [float(v) for v in bbox]
            eff_norm = list(world_to_norm(tuple(world_bbox), view_bbox)) if view_bbox else None
        else:
            raise ValueError("Either bbox or norm_bbox must be provided")

        out_path = crop_cad(
            file,
            bbox=bbox,
            norm_bbox=norm_bbox,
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
            "norm_coord_convention": "0..1000 top-left",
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
    ) -> str:
        """Detect multi-frame drawing sheets and return their CAD coordinates & title hints."""
        res = export_frames(file, layout=layout, auto_rotate=auto_rotate)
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
        """Run Phase 3 dimension override, leader->entity semantic graph, and closed-loop area audit."""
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
        file_old: str,
        file_new: str,
        layout: str = "auto",
        auto_rotate: bool = True,
        tol: float | None = None,
        ignore_layers: list[str] | None = None,
        out_dxf: str | None = None,
        out_pdf: str | None = None,
        out_jpg: str | None = None,
        max_px: int = 1200,
        max_kb: int = 150,
        font_dirs: list[str] | None = None,
    ):
        """Compare two CAD revisions geometrically/semantically and return redline image + diff JSON."""
        res = diff_drawings(
            file_old,
            file_new,
            layout=layout,
            auto_rotate=auto_rotate,
            tol=tol,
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
    def cad_doctor() -> str:
        """Check Python dependencies, SQLite R*Tree support, ODAFileConverter, Xvfb & CJK fonts."""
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
