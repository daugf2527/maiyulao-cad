#!/usr/bin/env python3
"""Independent T5 area oracle: ODA-converted DXF -> ezdxf (block-expanded, visibility & plot-aware) -> Shapely union.

Follows the T5 contract in `docs/agent_requirements.md`:
- Excludes invisible entities (`invisible=1`), OFF/FROZEN layers, and by default non-plotting layers
  (`Defpoints`, the dimensional-constraint system layers `*LayerNameForDynamicConstraint` /
  `*ADSK_CONSTRAINTS` / `*ADSK_CONSTRAINTS_<digits>`, and `Layer.plot == 0`).
- Excludes exploded `DIMENSION` and `ACAD_TABLE` annotation entities by default (annotations/schedules are not physical area boundaries).
- Reports both T5-aligned visible plottable linework faces (`grid=1e-6`) and raw linework alongside
  explicit closed-contour unions so definitional boundaries stay completely transparent.

Usage:
    uv run --no-project --with shapely --with ezdxf python scripts/eval/t5_oracle.py tests/fixtures/public_dwgs/*.dwg
    uv run --no-project --with shapely --with ezdxf python scripts/eval/t5_oracle.py --include-nonplot-layers file.dwg
"""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import math
import re
import sys
from pathlib import Path

import ezdxf
from ezdxf import xref
import shapely
from ezdxf import disassemble
from ezdxf import path as zpath
from shapely.geometry import LineString, Polygon
from shapely.ops import polygonize, unary_union

REPO = Path(__file__).resolve().parents[2]


def sha16(p: str | Path) -> str:
    return hashlib.sha256(Path(p).read_bytes()).hexdigest()[:16]


# Whole-name, case-insensitive, untrimmed: AutoCAD never plots its dimensional-constraint system
# layers, whatever their plot flag; a layer that only starts with such a name is ordinary.
_CONSTRAINT_LAYER = re.compile(
    r"\*(?:layernamefordynamicconstraint|adsk_constraints(?:_[0-9]+)?)", re.ASCII | re.IGNORECASE
)


def is_never_plotted_layer(layer_name: str) -> bool:
    return layer_name.lower() == "defpoints" or _CONSTRAINT_LAYER.fullmatch(layer_name) is not None


def is_layer_plottable(layer_name: str, layers: dict) -> bool:
    key = layer_name.lower()
    if is_never_plotted_layer(layer_name):
        return False
    ly = layers.get(key)
    if ly is not None and ly.dxf.get("plot", 1) == 0:
        return False
    return True


def _is_visible(e, layers: dict, *, include_nonplot: bool = False) -> bool:
    ly_name = e.dxf.get("layer", "0")
    ly = layers.get(ly_name.lower())
    if ly is not None and (ly.is_off() or ly.is_frozen()):
        return False
    if e.dxf.get("invisible", 0):
        return False
    if not include_nonplot and not is_layer_plottable(ly_name, layers):
        return False
    return True


def closed_polys(
    doc,
    expand_blocks: bool,
    include_hatch: bool = False,
    *,
    include_nonplot: bool = False,
    include_dimensions: bool = False,
) -> list[Polygon]:
    layers = {l.dxf.name.lower(): l for l in doc.layers}
    src = (
        doc.modelspace()
        if include_dimensions
        else [e for e in doc.modelspace() if e.dxftype() not in ("DIMENSION", "ACAD_TABLE")]
    )
    ents = disassemble.recursive_decompose(src) if expand_blocks else iter(src)
    polys: list[Polygon] = []
    for e in ents:
        try:
            if not _is_visible(e, layers, include_nonplot=include_nonplot):
                continue
            t = e.dxftype()
            pts = None
            if t == "CIRCLE":
                pts = list(e.flattening(0.0005 * e.dxf.radius))
            elif t == "ELLIPSE" and abs((e.dxf.end_param - e.dxf.start_param) - math.tau) < 1e-9:
                pts = list(e.flattening(0.0005 * e.dxf.major_axis.magnitude))
            elif t == "LWPOLYLINE" and e.closed:
                pts = (
                    list(e.flattening(0.01))
                    if any(e.get_points("b"))
                    else [(x, y) for x, y, *_ in e.get_points("xy")]
                )
            elif t == "POLYLINE" and e.is_closed and e.is_2d_polyline:
                pts = list(e.points())
            elif t == "HATCH" and include_hatch:
                continue
            if pts and len(pts) >= 3:
                pg = Polygon([(p[0], p[1]) for p in pts]).buffer(0)
                if pg.area > 0:
                    polys.append(pg)
        except Exception:
            continue
    return polys


class IncompleteReference(ValueError):
    """Only stable, non-identifying reason strings are exposed in reports."""


def _embed_xref(block, drawing):
    """Use the source directory, never the cache directory or an arbitrary DXF path."""
    import common

    if drawing is None:
        raise IncompleteReference("external_reference")
    root = Path(drawing).resolve().parent
    relative = Path(block.block.dxf.xref_path.replace("\\", "/"))
    target = (root / relative).resolve()
    if (relative.is_absolute() or not target.is_relative_to(root)
            or target.suffix.lower() not in (".dwg", ".dxf") or not target.is_file()):
        raise IncompleteReference("external_reference")
    converted = target if target.suffix.lower() == ".dxf" else common.dxf_for(target)
    if not converted.is_file():
        raise IncompleteReference("missing_external_conversion")
    child = ezdxf.readfile(converted)
    if any(b.block.is_xref for b in child.blocks):
        raise IncompleteReference("nested_external_reference")
    original = Counter(e.dxftype() for e in child.modelspace())
    block.block.dxf.xref_path = str(target)
    xref.embed(block, load_fn=lambda _: child)
    if Counter(e.dxftype() for e in block) != original:
        raise IncompleteReference("incomplete_external_reference")


# Reserve a quarter of the path tolerance for native arc chord error.
_BULGE_SAGITTA_FACTOR = 0.25


def _bulge_vertices(entity, sagitta):
    """Keep original WCS joins while ezdxf samples each native arc directly."""
    vertices = list(entity.vertices_in_wcs())
    if len(vertices) < 2:
        raise IncompleteReference("incomplete_polyline")
    if entity.closed:
        vertices.append(vertices[0])
    bulges = entity.get_points("b")
    segments = iter(entity.virtual_entities())
    yield vertices[0]
    for i, end in enumerate(vertices[1:]):
        segment = next(segments, None)
        bulge = bulges[i][0]
        if segment is None or segment.dxftype() != ("ARC" if bulge else "LINE"):
            raise IncompleteReference("incomplete_polyline")
        if bulge:
            # Virtual ARC entities always run counterclockwise in OCS.
            points = list(segment.flattening(sagitta * _BULGE_SAGITTA_FACTOR))
            if len(points) < 2:
                raise IncompleteReference("incomplete_arc")
            if bulge < 0:
                points.reverse()
            yield from points[1:-1]
        yield end
    if next(segments, None) is not None:
        raise IncompleteReference("unexpected_polyline_segment")


def visible_paths(doc, *, include_nonplot=False, include_dimensions=False,
                  check_invisible=True, strict=False, sagitta=0.01, drawing=None,
                  area_only=False, excluded=None, direct_keys=None):
    """Expand visible inserts before building a common XY reference for length and faces."""
    layers = {layer.dxf.name.lower(): layer for layer in doc.layers}
    mask = None

    def skipped(entity, reason):
        if strict:
            raise IncompleteReference("incomplete_block")

    def walk(entities, parent="0", ancestry=()):
        nonlocal mask
        for entity in entities:
            kind = entity.dxftype()
            name = entity.dxf.get("layer", "0")
            name = parent if name == "0" else name
            layer = layers.get(name.lower())
            if layer is not None and (layer.is_off() or layer.is_frozen()):
                continue
            if check_invisible and entity.dxf.get("invisible", 0):
                continue
            if strict and kind == "WIPEOUT":
                if ancestry:
                    raise IncompleteReference("nested_wipeout")
                boundary = Polygon([(p.x, p.y) for p in entity.boundary_path_wcs()])
                if not boundary.is_valid or boundary.area <= 0:
                    raise IncompleteReference("invalid_wipeout")
                mask = shapely.union(boundary, mask) if mask is not None else boundary
                continue
            if not include_nonplot and not is_layer_plottable(name, layers):
                continue
            if kind == "INSERT":
                block = entity.dxf.name.lower()
                if block in ancestry or len(ancestry) >= 64 or entity.block() is None:
                    if strict:
                        raise IncompleteReference("unresolved_block")
                    continue
                if strict and entity.block().block.is_xref:
                    _embed_xref(entity.block(), drawing)
                    layers.update({layer.dxf.name.lower(): layer for layer in doc.layers})
                for ref in entity.multi_insert() if entity.mcount > 1 else (entity,):
                    yield from walk(ref.virtual_entities(skipped_entity_callback=skipped),
                                    name, ancestry + (block,))
                continue
            if kind in ("DIMENSION", "ACAD_TABLE"):
                if include_dimensions:
                    yield from walk(disassemble.recursive_decompose([entity]), name, ancestry)
                continue
            # T5 does not stitch projected wireframes or multiline strokes into
            # planar boundaries. Record their absence from the independent length.
            if strict and (kind in ("3DSOLID", "BODY", "REGION", "SURFACE", "LOFTEDSURFACE",
                                    "EXTRUDEDSURFACE", "REVOLVEDSURFACE", "SWEPTSURFACE",
                                    "MLINE", "MESH") or (kind == "POLYLINE" and
                                    (entity.is_polygon_mesh or entity.is_poly_face_mesh))):
                if not area_only:
                    raise IncompleteReference("unverified_projected_length")
                if excluded is not None:
                    excluded[kind] += 1
                continue
            try:
                if kind == "LINE":
                    points = (entity.dxf.start, entity.dxf.end)
                elif kind in ("LWPOLYLINE", "POLYLINE", "ARC", "CIRCLE", "ELLIPSE", "SPLINE"):
                    if kind == "POLYLINE" and not (entity.is_2d_polyline or entity.is_3d_polyline):
                        if strict:
                            raise IncompleteReference("mesh_projection")
                        continue
                    if strict and kind == "LWPOLYLINE" and entity.has_arc:
                        points = _bulge_vertices(entity, sagitta)
                    elif kind in ("LWPOLYLINE", "POLYLINE"):
                        points = zpath.make_path(entity).flattening(sagitta)
                    else:
                        points = entity.flattening(sagitta)
                else:
                    if strict and kind not in (
                        "TEXT", "MTEXT", "ATTDEF", "ATTRIB", "POINT", "HATCH", "SOLID",
                        "LEADER", "MULTILEADER", "TOLERANCE", "RAY", "XLINE", "IMAGE",
                        "3DFACE", "PDFREFERENCE",
                    ):
                        raise IncompleteReference("unsupported_geometry")
                    continue
                xy = [(p[0], p[1]) for p in points]
                if len(xy) >= 2:
                    line = LineString(xy)
                    if mask is not None and mask.intersects(line):
                        shape = Polygon(line) if line.is_ring else line
                        if mask.covers(shape):
                            continue
                        overlap = mask.intersection(shape)
                        fraction = (overlap.area / shape.area if line.is_ring
                                    else overlap.length / shape.length if shape.length else 0)
                        if fraction >= 0.85:
                            continue
                    if direct_keys is not None:
                        handle = entity.dxf.get("handle")
                        if ancestry or not handle or handle == "0":
                            raise IncompleteReference("requires_instance_identity")
                        direct_keys.append((handle.upper(), kind))
                    yield line
                elif strict:
                    raise ValueError("incomplete curve")
            except Exception:
                if strict:
                    raise

    # Process front to back so masks affect earlier entities only.
    model = doc.modelspace()
    yield from walk(model.entities_in_redraw_order(reverse=True) if strict else model)


def closed_net(paths):
    """Accept simple contours, including unambiguous endpoint-connected chains."""
    if not paths:
        return None
    polygons = []
    chains = []
    for path in paths:
        if not path.is_valid or path.length == 0:
            return None
        if path.is_ring:
            polygons.append(Polygon(path))
        else:
            chains.append(path)
    if chains:
        merged = shapely.line_merge(shapely.MultiLineString(chains))
        if merged.is_empty or not merged.is_simple:
            return None
        for ring in shapely.get_parts(merged):
            if not ring.is_ring:
                return None
            polygons.append(Polygon(ring))
    return _nested_areas(polygons)[0]


def _nested_areas(polygons, *, audit=None):
    if any(not p.is_valid or p.area <= 0 for p in polygons):
        return None, None
    levels = []
    tree = shapely.STRtree(polygons)
    depths = {}
    for i in sorted(range(len(polygons)), key=lambda i: -polygons[i].area):
        poly = polygons[i]
        parents = tree.query(poly, predicate="covered_by")
        depth = 1 + max((depths[j] for j in parents if polygons[j].area > poly.area), default=-1)
        depths[i] = depth
        if depth == len(levels):
            levels.append([])
        levels[depth].append(poly)
    areas = [shapely.union_all(level).area for level in levels]
    if audit is not None:
        audit.update(counts=[len(level) for level in levels], areas=areas)
    return math.fsum((-1) ** i * area for i, area in enumerate(areas)), areas[0] if areas else 0.0


def _planar_net(paths, grid, *, capture=None, ring_paths=None, graph=None, audit=None):
    """T5 keeps explicit boundaries intact. Only open linework forms a planar graph."""
    rings, edges = [], []
    if any(not line.is_valid and line.length != 0 for line in paths):
        raise IncompleteReference("invalid_path")
    nonzero = [line for line in paths if line.length != 0]
    linear_rings = 0
    for index, (raw, line) in enumerate(zip(nonzero, shapely.set_precision(nonzero, grid))):
        # A rank-one projection encloses no XY area. Check the original
        # coordinates, before a precision grid could erase a narrow region.
        if raw.is_closed and raw.convex_hull.geom_type == "LineString":
            linear_rings += 1
            continue
        if line.is_empty:
            raise IncompleteReference("collapsed_path")
        if not line.is_closed:
            edges.append(line)
            if graph is not None:
                graph.setdefault("inputs", []).append((index, line))
            continue
        if raw.is_closed and line.convex_hull.geom_type == "LineString":
            line = raw
        if len(line.coords) < 4:
            raise IncompleteReference("collapsed_ring")
        # GEOS linework repair uses even-odd filling for an individual crossing ring.
        repaired = shapely.make_valid(Polygon(line))
        start = len(rings)
        for part in shapely.get_parts(repaired):
            if part.geom_type != "Polygon":
                raise IncompleteReference("ambiguous_ring")
            rings.extend(Polygon(r) for r in (part.exterior, *part.interiors))
        if ring_paths is not None:
            # Only an intact simple ring can be replayed against its pre-grid path.
            intact = raw.is_ring and line.is_ring and len(rings) == start + 1
            ring_paths.extend([index if intact else None] * (len(rings) - start))
    noded = shapely.union_all(edges, grid_size=grid)
    if graph is not None:
        graph.update(noded=noded, first_face=len(rings))
    faces, cuts, dangles, invalid = shapely.polygonize_full(shapely.get_parts(noded))
    if not invalid.is_empty:
        raise IncompleteReference("invalid_polygonization")
    # Cuts and dangling edges do not bound faces. Each enclosed face contributes
    # its shell exactly once, including the shells of islands in larger faces.
    rings.extend(Polygon(face.exterior) for face in faces.geoms)
    if ring_paths is not None:
        ring_paths.extend([None] * len(faces.geoms))
    if capture is not None:
        capture.extend(rings)
    net, gross = _nested_areas(rings, audit=audit)
    if net is None or not math.isfinite(net) or net < 0:
        raise IncompleteReference("invalid_contours")
    return dict(net=net, gross=gross, grid=grid, rings=len(rings), faces=len(faces.geoms),
                zero_length=len(paths) - len(nonzero), linear_rings=linear_rings,
                cuts=len(cuts.geoms), dangles=len(dangles.geoms))


def net_reference(doc, *, drawing=None):
    """Check convergence independently of CLI output, including the T5 snap grid."""
    from common import REFERENCE_GRIDS, REFERENCE_SAGITTAS, net_converged

    samples = []
    try:
        for sagitta in REFERENCE_SAGITTAS:
            paths = list(visible_paths(doc, strict=True, sagitta=sagitta, drawing=drawing,
                                       area_only=True))
            for grid in REFERENCE_GRIDS:
                samples.append(dict(sagitta=sagitta, bulge_sagitta=sagitta * _BULGE_SAGITTA_FACTOR,
                                    **_planar_net(paths, grid)))
        values = [s["net"] for s in samples]
        if not net_converged(values):
            # Keep fixed-grid estimates for diagnosis only. A numerically
            # stable curve approximation cannot certify an unstable graph.
            estimates = []
            for coarse, fine in zip(samples[:len(REFERENCE_GRIDS)], samples[-len(REFERENCE_GRIDS):]):
                if net_converged([coarse["net"], fine["net"]]):
                    estimates.append(dict(grid=fine["grid"], net=fine["net"],
                                          faces=fine["faces"], dangles=fine["dangles"]))
            return dict(net=None, reason="unstable_net_reference", samples=samples,
                        fixed_grid_estimates=estimates)
        return dict(net=values[-1], samples=samples)
    except IncompleteReference as exc:
        return dict(net=None, reason=str(exc), samples=samples)


def drawing_reference(doc, drawing):
    excluded = Counter()
    paths = list(visible_paths(doc, strict=True, drawing=drawing, area_only=True, excluded=excluded))
    try:
        initial = _planar_net(paths, 1e-6)
        gross = initial["gross"]
        evidence = net_reference(doc, drawing=drawing)
    except IncompleteReference as exc:
        gross = None
        evidence = dict(net=None, reason=str(exc), samples=[])
    return dict(**evidence, gross=gross, projected_entities=dict(excluded),
                length=None if excluded else math.fsum(line.length for line in paths),
                zero_length=sum(line.length == 0 for line in paths),
                source_entities=len(doc.modelspace()), visible_paths=len(paths))


def extract_linework_faces(
    doc,
    *,
    check_invisible: bool = True,
    include_nonplot: bool = False,
    include_dimensions: bool = False,
    grid_size: float | None = 1e-6,
    strict: bool = False,
    paths=None,
) -> tuple[list[Polygon], float]:
    """Planar arrangement of visible block-expanded linework (independent of cadpeek's loop builder)."""
    lines = paths if paths is not None else list(visible_paths(
        doc, include_nonplot=include_nonplot, include_dimensions=include_dimensions,
        check_invisible=check_invisible, strict=strict,
    ))
    if not lines:
        return [], 0.0
    noded = (
        shapely.unary_union(lines)
        if grid_size is None
        else shapely.unary_union(lines, grid_size=grid_size)
    )
    faces = [f for f in polygonize(noded) if f.area > 0]
    u = shapely.unary_union(faces) if faces else None
    return faces, (u.area if u else 0.0)


def linework_faces(
    doc,
    *,
    check_invisible: bool = True,
    include_nonplot: bool = False,
    include_dimensions: bool = False,
    grid_size: float | None = 1e-6,
) -> tuple[int, float]:
    faces, area = extract_linework_faces(
        doc,
        check_invisible=check_invisible,
        include_nonplot=include_nonplot,
        include_dimensions=include_dimensions,
        grid_size=grid_size,
    )
    return len(faces), area


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description="Independent T5 area oracle on ODA-converted DXFs")
    ap.add_argument("--include-nonplot-layers", action="store_true")
    ap.add_argument("--include-dimensions", action="store_true")
    ap.add_argument("dwgs", nargs="+")
    args = ap.parse_args(argv)

    for dwg in args.dwgs:
        dxf = REPO / ".oracle_eval" / "dxf" / f"{sha16(dwg)}.dxf"
        if not dxf.is_file():
            print(Path(dwg).name, "NO_ORACLE_DXF")
            continue
        doc = ezdxf.readfile(dxf)
        # 1e-6 snap grid avoids IEEE-754 sub-micron micro-gaps opening closed rooms
        # when invisible dynamic-block entities are filtered out.
        nf_t5, ua_t5 = linework_faces(
            doc,
            check_invisible=True,
            include_nonplot=args.include_nonplot_layers,
            include_dimensions=args.include_dimensions,
            grid_size=1e-6,
        )
        nf_raw, ua_raw = linework_faces(
            doc,
            check_invisible=False,
            include_nonplot=True,
            include_dimensions=True,
            grid_size=None,
        )
        print(
            Path(dwg).name.ljust(38),
            f"T5-plottable(1e-6): n={nf_t5} union(gross)={ua_t5:.3f} | raw: n={nf_raw} union={ua_raw:.3f}",
        )
        out = []
        for exp in (False, True):
            ps = closed_polys(
                doc,
                exp,
                False,
                include_nonplot=args.include_nonplot_layers,
                include_dimensions=args.include_dimensions,
            )
            u = unary_union(ps) if ps else None
            out.append(
                f"{'expanded' if exp else 'top-level'}: n={len(ps)} sum={sum(p.area for p in ps):.3f} union={u.area if u else 0:.3f}"
            )
        print(Path(dwg).name.ljust(38), " | ".join(out))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
