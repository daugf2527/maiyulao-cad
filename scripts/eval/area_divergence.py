"""Replay independent DXF area disagreements, without changing either result."""

import argparse
from collections import Counter
import json
import math
import os
from pathlib import Path
import tempfile

import ezdxf
from ezdxf.lldxf.tagwriter import TagCollector
import shapely

from action_sweep import verified_jobs
from area_sweep import content_hash
from common import cad_bin, quantity
from saferun import safe_run
import t5_oracle


def closure_candidate(spline):
    """Select unflagged, clamped splines for offline experiments only."""
    order = spline.dxf.degree + 1
    points, knots = spline.control_points, spline.knots
    return (not (spline.dxf.flags & 3) and 2 <= order <= len(points)
            and len(knots) == len(points) + order
            and tuple(points[0]) == tuple(points[-1])
            and knots[0] < knots[order] and knots[-order - 1] < knots[-1]
            and len(set(knots[:order])) == len(set(knots[-order:])) == 1)


def isolate_splines(path, first, second, evaluate, *, mark_closed=False):
    """Remove or flag two disjoint sets of direct Model splines on independent copies."""
    before = content_hash(path)
    groups = [tuple(first), tuple(second)]
    handles = groups[0] + groups[1]
    if not all(groups) or len(set(handles)) != len(handles):
        raise ValueError("empty or overlapping spline selection")
    doc = ezdxf.readfile(path)
    splines = list(doc.modelspace().query("SPLINE"))
    available = {e.dxf.handle for e in splines}
    if len(available) != len(splines):
        raise ValueError("ambiguous spline handles")
    if not set(handles) <= available:
        raise ValueError("expected direct Model splines")
    if mark_closed and not all(closure_candidate(doc.entitydb[h]) for h in handles):
        raise ValueError("expected unflagged clamped splines with identical endpoints")

    def model_tags(drawing):
        for entity in drawing.modelspace():
            yield TagCollector.dxftags(entity, drawing.dxfversion)

    def sample(drawing):
        result = evaluate(drawing)
        if (result["status"] != "reference" or result["oracle"] is None
                or not all(math.isfinite(result[k]) for k in ("net", "oracle"))):
            raise ValueError("incomplete isolation evidence")
        return result

    runs = {"original": sample(path)}
    with tempfile.TemporaryDirectory() as tmp:
        for name, selected in (("control", ()), ("first", groups[0]),
                               ("second", groups[1]), ("both", handles)):
            copy = ezdxf.readfile(path)
            for handle in selected:
                if mark_closed:
                    copy.entitydb[handle].closed = True
                else:
                    copy.modelspace().delete_entity(copy.entitydb[handle])
            target = Path(tmp) / (name + ".dxf")
            copy.saveas(target)
            saved = ezdxf.readfile(target)
            kept = [e.dxf.handle for e in saved.modelspace().query("SPLINE")]
            if Counter(kept) != Counter(available if mark_closed else available - set(selected)):
                raise ValueError("unexpected spline membership")
            if mark_closed and name == "control":
                # A DXF rewrite may omit explicit defaults such as BYLAYER.
                control = saved
            elif mark_closed:
                for handle in selected:
                    if not saved.entitydb[handle].closed:
                        raise ValueError("missing closure flag")
                    saved.entitydb[handle].closed = False
                if (len(saved.modelspace()) != len(control.modelspace())
                        or any(a != b for a, b in zip(model_tags(saved), model_tags(control)))):
                    raise ValueError("unexpected Model changes beyond closure flags")
            runs[name] = sample(target)
            if name == "control" and runs[name] != runs["original"]:
                raise ValueError("empty rewrite changed observations")
            if mark_closed and runs[name]["oracle"] != runs["original"]["oracle"]:
                raise ValueError("closure flags changed independent area")
    if content_hash(path) != before:
        raise ValueError("drawing changed during isolation")
    gaps = {name: r["oracle"] - r["net"] for name, r in runs.items()}
    effects = {name: gaps["control"] - gaps[name] for name in ("first", "second", "both")}
    return dict(sha256=before, groups=groups, runs=runs, gaps=gaps, effects=effects,
                **({"operation": "mark_closed"} if mark_closed else {}),
                interaction=math.fsum([effects["both"], -effects["first"], -effects["second"]]))


def query_paths(doc, query, direct_keys=None):
    """Replay visible query chords through the DXF reference, without re-fitting curves."""
    if (query.get("ok") is not True or query["active_layout"].lower() != "model"
            or query["offset"] or query["next_offset"] is not None or query["truncated"]
            or query["total"] != len(query["entities"])):
        raise ValueError("incomplete query export")
    layers = {layer.dxf.name.lower(): layer for layer in doc.layers}
    paths = []
    for row in query["entities"]:
        if (row["etype"] not in ("LINE", "ARC", "ELLIPSE", "CIRCLE", "SPLINE",
                                 "LWPOLYLINE", "POLYLINE")
                or row.get("occluded_by_wipeout")
                or not t5_oracle.is_layer_plottable(row["layer"], layers)):
            continue
        points = row["points"]
        if len(points) < 2:
            raise ValueError("missing query chord")
        # Keep self-crossing closed paths as linework until the same GEOS
        # make_valid stage used by the original DXF reference.
        if row["closed"] and points[0] != points[-1]:
            points = [*points, points[0]]
        if direct_keys is not None:
            if (row["source_document_id"] != 0 or row["space"].lower() != "model"
                    or row.get("insert_handle_path") or row.get("block_path")
                    or row.get("sub_id") is not None or not row["handle"]
                    or row["handle_hex"] != format(row["handle"], "X")):
                raise ValueError("requires direct model-space source")
            direct_keys.append((row["handle_hex"], row["etype"]))
        paths.append(shapely.LineString(points))
    return paths


def query_graph(doc, query, grid):
    paths = query_paths(doc, query)
    return dict(paths=len(paths), **t5_oracle._planar_net(paths, grid))


def contact_changes(doc, keys, raw, ordered, affected, grid):
    """Keep point contacts separate from changes in noded faces."""
    from ezdxf.math import ConstructionLine

    seen = set()
    for i in affected:
        for j, other in enumerate(keys):
            if i == j or (j, i) in seen:
                continue
            seen.add((i, j))
            counts = []
            for lines in (raw, ordered):
                hit = shapely.intersection(lines[i], lines[j], grid_size=grid)
                if not hit.is_empty and hit.geom_type not in ("Point", "MultiPoint"):
                    break
                counts.append(int(shapely.get_num_coordinates(hit)))
            if len(counts) != 2 or counts[0] == counts[1]:
                continue
            result = dict(source=keys[i], other=other, reference=counts[0], query=counts[1])
            if keys[i][1] == "ARC" and other[1] == "LINE":
                arc = doc.entitydb[keys[i][0]]
                line = doc.entitydb[other[0]]
                if tuple(arc.dxf.extrusion) == (0., 0., 1.):
                    segment = ConstructionLine(line.dxf.start, line.dxf.end)
                    curve = arc.construction_tool()
                    result.update(arc_xy=len(curve.intersect_line(segment)),
                                  circle_xy=len(curve.circle.intersect_line(segment)),
                                  coplanar=arc.dxf.center.z == line.dxf.start.z == line.dxf.end.z)
            yield result


def swap_paths(doc, query, drawing, grid):
    """For direct entities only, exchange one path at a time in both directions."""
    raw_keys, query_keys = [], []
    raw = list(t5_oracle.visible_paths(doc, strict=True, sagitta=1e-5, drawing=drawing,
                                       area_only=True, direct_keys=raw_keys))
    chords = query_paths(doc, query, query_keys)
    counts = Counter(raw_keys)
    if not counts or counts != Counter(query_keys) or max(counts.values()) != 1:
        raise ValueError("missing or ambiguous paths")
    lookup = dict(zip(query_keys, chords, strict=True))
    ordered = [lookup[k] for k in raw_keys]

    def evaluate(paths):
        result = t5_oracle._planar_net(paths, grid)
        return dict(rings=result["rings"], net=result["net"], faces=result["faces"])

    a, b = evaluate(raw), evaluate(chords)
    reordered = evaluate(ordered)
    if reordered["rings"] != b["rings"] or reordered["faces"] != b["faces"]:
        raise ValueError("order-sensitive baseline")
    changes = []
    affected = []
    tested = Counter()
    for i, (key, ref, got) in enumerate(zip(raw_keys, raw, ordered, strict=True)):
        if ref.equals_exact(got, 0):
            continue
        tested[key[1]] += 1
        raw[i], ordered[i] = got, ref
        forward, backward = evaluate(raw), evaluate(ordered)
        raw[i], ordered[i] = ref, got
        if forward["rings"] != a["rings"] or backward["rings"] != reordered["rings"]:
            affected.append(i)
            changes.append(dict(handle_hex=key[0], etype=key[1], original=len(ref.coords),
                                query=len(got.coords), forward=forward, backward=backward,
                                hausdorff=ref.hausdorff_distance(got)))
    contacts = list(contact_changes(doc, raw_keys, raw, ordered, affected, grid))
    for i in affected:
        raw[i], ordered[i] = ordered[i], raw[i]
    return dict(paths=len(raw), tested=tested, reference=a, query=b, reordered=reordered,
                changes=changes, contacts=contacts,
                together_forward=evaluate(raw), together_backward=evaluate(ordered))


def coverage_disagreements(rings, grid):
    """Flag false covers within one grid step. Never use the buffer to assign parents."""
    tree = shapely.STRtree(rings)
    padded = {}
    for i, inner in enumerate(rings):
        for j in sorted(tree.query(inner)):
            outer = rings[j]
            if outer.area <= inner.area or outer.covers(inner):
                continue
            if j not in padded:
                padded[j] = shapely.set_precision(outer, 0).buffer(grid)
            if not padded[j].covers(inner):
                continue
            diff = inner.difference(outer)
            yield dict(inner=i, outer=int(j), inner_area=inner.area,
                       outer_area=outer.area, outside=diff.area, empty=diff.is_empty)


def _pair_checks(cases, indices, nonzero, lifted):
    checks = {}
    for n, case in enumerate(cases):
        sides = (case["inner"], case["outer"])
        if not any(i in lifted for i in sides):
            continue
        pair = [shapely.Polygon(nonzero[indices[i]]) if indices[i] is not None
                else lifted.get(i) for i in sides]
        if all(isinstance(p, shapely.Polygon) for p in pair):
            inner, outer = pair
            checks[n] = dict(covers=bool(outer.covers(inner)), outside=inner.difference(outer).area)
    return checks


def _contact_effect(rings, cases, relations, net):
    """Counterfactual only. Drop each touching inner shell once, keeping overlap cases."""
    touches = set()
    overlaps = set()
    for case, relation in zip(cases, relations, strict=True):
        if relation[0] == "F" and relation[4] in "01":
            touches.add(case["inner"])
        else:
            overlaps.add(case["inner"])
    removed = touches - overlaps
    if not removed:
        return None
    remaining = [p for i, p in enumerate(rings) if i not in removed]
    alternate, _ = t5_oracle._nested_areas(remaining)
    return dict(removed=sorted(removed), net=alternate,
                delta=alternate - net if alternate is not None else None)


def coverage_stages(paths, grid, *, lineage=None):
    """Keep original path ordinals among nonzero paths. No geometry is repaired for matching."""
    rings, indices = [], []
    graph = {} if lineage else None
    report = t5_oracle._planar_net(paths, grid, capture=rings, ring_paths=indices, graph=graph)
    if len(indices) != len(rings):
        raise ValueError("missing ring lineage")
    nonzero = [p for p in paths if p.length != 0]
    cases = list(coverage_disagreements(rings, grid))
    for case in cases:
        pair = [indices[case[k]] for k in ("inner", "outer")]
        case["nonzero_paths"] = pair
        if None in pair:
            case["stage"] = "unresolved_ring_source"
            continue
        inner, outer = (shapely.Polygon(nonzero[i]) for i in pair)
        case["before_covers"] = bool(outer.covers(inner))
        case["before_outside"] = inner.difference(outer).area
        case["stage"] = "grid" if case["before_covers"] else "before_grid"
    result = dict(net=report["net"], gross=report["gross"], rings=len(rings), grid=grid, pairs=cases)
    if graph is not None and cases:
        from edge_lineage import floating_faces, grid_walks, pregrid_walks
        result["relations"] = [rings[c["outer"]].relate(rings[c["inner"]]) for c in cases]
        effect = _contact_effect(rings, cases, result["relations"], report["net"])
        if effect is not None:
            result["contact_effect"] = effect
        targets = {c[k] for c in cases for k in ("inner", "outer") if c[k] >= graph["first_face"]}
        if targets:
            try:
                result["lineage"] = grid_walks(lineage, grid, graph["inputs"], graph["noded"],
                                               rings, targets)
            except ValueError as exc:
                result["lineage_review"] = str(exc)
            else:
                evidence = result["lineage"]
                lifted = pregrid_walks(grid, graph["inputs"], nonzero, rings, evidence["walks"])
                evidence["pregrid"] = {i: p if isinstance(p, str) else "intact"
                                       for i, p in lifted.items()}
                evidence["pregrid_pairs"] = _pair_checks(cases, indices, nonzero, lifted)
                if "split_chord" in evidence["pregrid"].values():
                    try:
                        floating, matched = floating_faces(
                            lineage, grid, graph["inputs"], nonzero, rings, evidence["walks"])
                    except ValueError as exc:
                        evidence["floating_review"] = str(exc)
                    else:
                        floating["pairs"] = _pair_checks(cases, indices, nonzero, matched)
                        evidence["floating"] = floating
    return result


def diagnose(paths, loops):
    rings = []
    grid = 1e-7
    reference = t5_oracle._planar_net(paths, grid, capture=rings)
    # These are exported chords. They cannot stand in for analytic curve areas.
    if loops["total"] != len(loops["loops"]) or loops.get("truncated"):
        raise ValueError("incomplete loop export")
    exported = [shapely.Polygon(loop["vertices"]) for loop in loops["loops"]
                if len(loop["vertices"]) >= 3]
    complete = len(exported) == loops["total"]
    chord_net, _ = t5_oracle._nested_areas(exported) if complete else (None, None)
    return dict(loops=loops["total"], rings=len(rings), faces=reference["faces"],
                sources=Counter(x["source"] for x in loops["loops"]),
                measured=quantity(loops, "total_net_area"), reference=reference["net"],
                gross_diff=quantity(loops, "total_gross_area") - reference["gross"],
                exported_chord_net=chord_net,
                grid=grid, coverage=list(coverage_disagreements(rings, grid)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("inventory", type=Path)
    parser.add_argument("paired", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--directory", action="append", type=Path, default=[])
    parser.add_argument("--dataset", action="append", default=[])
    parser.add_argument("--swap-direct", action="store_true",
                        help="exchange direct Model paths when the two GEOS ring counts differ")
    args = parser.parse_args()
    jobs = {(row["group"], row["path_id"]): path for path, row in verified_jobs(args)}
    cli = Path(cad_bin())
    binary = content_hash(cli)
    cases = [v for v in json.loads(args.paired.read_text())["differences"]
             if "reference_mismatch" in v["issues"]]
    if not cases:
        parser.error("no reference disagreements")
    summary = Counter()
    with args.output.open("x") as out:
        for case in cases:
            path = jobs.pop((case["group"], case["path_id"]))
            if path.suffix.lower() != ".dxf" or content_hash(path) != case["sha256"]:
                raise ValueError("wrong drawing")
            def export(action, option, *, path=path):
                result = safe_run([str(cli), action, str(path), "--layout", "Model",
                                   option, "--limit", "0", "--json"], timeout=150, mem_mb=3072,
                                  env=dict(os.environ, RAYON_NUM_THREADS="1",
                                           CADPEEK_WORKING_SET_MB="1536"))
                if result["rc"]:
                    raise ValueError(f"{action} export failed: {result['rc']}")
                return json.loads(result["out"])

            doc = ezdxf.readfile(path)
            query = export("query", "--include-points")
            paths = list(t5_oracle.visible_paths(doc, strict=True, area_only=True,
                                                 drawing=path, sagitta=1e-5))
            row = diagnose(paths, export("measure", "--loops"))
            row["input_paths"] = len(paths)
            row["query_graph"] = query_graph(doc, query, row["grid"])
            summary["path_count_diff"] += len(paths) != row["query_graph"]["paths"]
            summary["query_ring_diff"] += row["rings"] != row["query_graph"]["rings"]
            if args.swap_direct and row["rings"] != row["query_graph"]["rings"]:
                row["swaps"] = swap_paths(doc, query, path, row["grid"])
                summary["swapped_drawings"] += 1
            if (row["measured"] != case["measured"] or row["reference"] != case["reference"]
                    or content_hash(path) != case["sha256"]):
                raise ValueError("baseline not reproduced")
            summary["paths"] += 1
            summary["count_diff"] += row["loops"] != row["rings"]
            summary["boundary_sensitive"] += bool(row["coverage"])
            summary["empty_difference"] += any(c["empty"] for c in row["coverage"])
            print(json.dumps(dict(row, group=case["group"], path_id=case["path_id"],
                                  sha256=case["sha256"], binary=binary), allow_nan=False),
                  file=out, flush=True)
    if content_hash(cli) != binary:
        raise ValueError("binary changed")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
