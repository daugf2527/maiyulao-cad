"""Offline comparison of trusted fixtures. DWG optional flags are storage evidence only."""

import argparse
import hashlib
import json
import math
import subprocess
from collections import Counter, defaultdict
from pathlib import Path


def rows(path):
    with path.open() as src:
        yield from map(json.loads, src)


def equal(a, b):
    if isinstance(a, bool) or isinstance(b, bool):
        return a is b
    if isinstance(a, dict) and "x" in a:
        a = [a[k] for k in "xyzw" if k in a]
    if isinstance(b, dict) and "x" in b:
        b = [b[k] for k in "xyzw" if k in b]
    if isinstance(a, list) and isinstance(b, list):
        return len(a) == len(b) and all(equal(u, v) for u, v in zip(a, b, strict=True))
    if isinstance(a, (int, float)) and isinstance(b, (int, float)):
        return math.isclose(a, b, abs_tol=1e-12, rel_tol=1e-13)
    return a == b


def polyline_children(record, parent, refs):
    """Verify child identity independently, including the pre-2004 linked form."""
    vertices = next(iter(record["entity"].values()))["vertices"]
    ids = [v.get("handle") for v in vertices]
    if not ids or not all(ids) or not refs:
        return None
    owner = int(record["handle"], 16)
    if "vertex" in parent:
        if ids != [v[-1] for v in parent["vertex"]]:
            raise ValueError("vertex order mismatch")
    elif not (parent.get("first_vertex") and parent.get("last_vertex")):
        return None
    elif (ids[0], ids[-1]) != (parent["first_vertex"][-1], parent["last_vertex"][-1]):
        raise ValueError("vertex endpoints mismatch")
    if len(set(ids)) != len(ids):
        raise ValueError("duplicate vertex handle")
    children = []
    for i, handle in enumerate(ids):
        child = refs.get(format(handle, "X"))
        if not child or not child.get("ownerhandle"):
            return None
        if (child["ownerhandle"][-1] != owner
                or child.get("entity") != parent["entity"].replace("POLYLINE", "VERTEX")):
            raise ValueError("vertex owner or type mismatch")
        if "vertex" not in parent and i + 1 < len(ids):
            if child.get("nolinks") == 1:
                following = handle + 1
            elif child.get("next_entity"):
                following = child["next_entity"][-1]
            else:
                return None
            if following != ids[i + 1]:
                raise ValueError("vertex chain mismatch")
        children.append(child)
    return children


def entity_classes(oracle):
    classes = {}
    for entry in oracle.get("CLASSES", []):
        number = entry.get("number")
        if type(number) is int and number >= 500:
            name = entry.get("dxfname") if entry.get("item_class_id") == 498 else None
            classes[number] = name if number not in classes else None
    return classes


def add_vertex_widths(reference, values):
    """Require a bijection before enriching an independent JSON export."""
    widths = {}
    for handle, start, end in values:
        if type(handle) is not int or handle <= 0 or handle in widths or not all(
            type(x) in (float, int) and math.isfinite(x) for x in (start, end)
        ):
            raise ValueError("invalid or duplicate width record")
        widths[handle] = start, end
    for obj in reference["OBJECTS"]:
        if obj.get("entity") != "VERTEX_2D":
            continue
        pair = widths.pop(obj["handle"][-1], None)
        if pair is None:
            raise ValueError("missing vertex width")
        for key, value in zip(("start_width", "end_width"), pair, strict=True):
            if key in obj and not equal(obj[key], value):
                raise ValueError("conflicting vertex width")
            obj[key] = value
    if widths:
        raise ValueError("unbound vertex width")


def compare(record, other, refs=None, classes=None, version=None):
    kind = record["type"]
    raw = next(iter(record["entity"].values()))
    if not other:
        return {"identity": "reader_only"}
    if other.get("object") == "UNKNOWN_OBJ" or other.get("entity") == "UNKNOWN_ENT":
        if classes and classes.get(other.get("type")) == kind:
            return {"identity": "class_only"}
        return {"identity": "oracle_unknown"}
    same_family = {
        "POLYLINE": {"POLYLINE_2D", "POLYLINE_3D", "POLYLINE_PFACE"},
        "DIMENSION_ANGULAR_3POINT": {"DIMENSION_ANG3PT"},
        "DIMENSION_ANGULAR_2LINE": {"DIMENSION_ANG2LN"},
    }
    if other["entity"] != kind and other["entity"] not in same_family.get(kind, ()):
        return {"identity": "type_review"}
    names = {
        "normal": "extrusion",
        "major_axis": "sm_axis",
        "minor_axis_ratio": "axis_ratio",
        "start_parameter": "start_angle",
        "end_parameter": "end_angle",
        "insert_point": "ins_pt",
        "insertion_point": "ins_pt",
        "dwg_scenario": "scenario",
        "control_points": "ctrl_pts",
        "fit_points": "fit_pts",
        "begin_tangent": "beg_tan_vec",
        "end_tangent": "end_tan_vec",
        "constant_width": "const_width",
    }
    pairs = {
        k: raw[k]
        for k in [
            "start",
            "end",
            "center",
            "radius",
            "start_angle",
            "end_angle",
            "rotation",
            "thickness",
            "elevation",
            "degree",
            "knots",
            *names,
        ]
        if k in raw
    }
    if kind == "POINT":
        names["x_axis_angle"] = "x_ang"
        pairs.update({k: raw[k] for k in ("location", "x_axis_angle") if k in raw})
        if all(other.get(k) is not None for k in "xyz"):
            other = dict(other, location=[other[k] for k in "xyz"])
    if kind == "POLYLINE" and other["entity"] in ("POLYLINE_2D", "POLYLINE_3D"):
        planar = other["entity"] == "POLYLINE_2D"
        if ("Polyline2D" if planar else "Polyline3D") not in record["entity"]:
            return {"identity": "type_review"}
        other = dict(other)
        vertices = raw["vertices"]
        children = polyline_children(record, other, refs)
        if type(other.get("flag")) is int:
            other["is_closed"] = bool(other["flag"] & 1)
            other["plinegen"] = bool(other["flag"] & 128)
        if planar:
            pairs.update(is_closed=bool(raw["flags"]["bits"] & 1),
                         plinegen=bool(raw["flags"]["bits"] & 128),
                         default_widths=[raw["start_width"], raw["end_width"]],
                         points=[[v["location"][k] for k in "xy"] for v in vertices],
                         bulges=[v["bulge"] for v in vertices])
            if all(other.get(k) is not None for k in ("start_width", "end_width")):
                other["default_widths"] = [other["start_width"], other["end_width"]]
            if children and all(v.get("bulge") is not None for v in children):
                other["bulges"] = [v["bulge"] for v in children]
            for items, target in ((vertices, pairs), (children, other)):
                if not items:
                    continue
                if all(v.get("start_width") is not None and v.get("end_width") is not None for v in items):
                    target["widths"] = [[v["start_width"], v["end_width"]] for v in items]
                if all(v.get("id") is not None for v in items):
                    target["vertexids"] = [v["id"] for v in items]
        else:
            pairs.update(is_closed=raw["flags"]["closed"],
                         vertices=[v["position"] for v in vertices])
        if children and all(v.get("point") for v in children):
            other["points" if planar else "vertices"] = [
                v["point"][:2] if planar else v["point"] for v in children]
    if kind == "LWPOLYLINE":
        pairs["points"] = [p["location"] for p in raw["vertices"]]
        pairs["bulges"] = [p["bulge"] for p in raw["vertices"]]
        if all("start_width" in v and "end_width" in v for v in raw["vertices"]):
            pairs["widths"] = [[v["start_width"], v["end_width"]] for v in raw["vertices"]]
        if all("vertex_id" in v for v in raw["vertices"]):
            pairs["vertexids"] = [v["vertex_id"] for v in raw["vertices"]]
        other = dict(other)
        if "flag" in other:
            for key, bit in (("is_closed", 512), ("plinegen", 256)):
                if key in raw:
                    pairs[key] = raw[key]
                    other[key] = bool(other["flag"] & bit)
        if other.get("widths"):
            other["widths"] = [[v["start"], v["end"]] for v in other["widths"]]
    if kind == "SPLINE":
        original_keys = other.keys()
        other = dict(other)
        aliases = {"knot_tolerance": "knot_tol", "control_tolerance": "ctrl_tol",
                       "fit_tolerance": "fit_tol", "dwg_flags1": "splineflags",
                       "knot_parameterization": "knotparam"}
        names.update(aliases)
        pairs.update({k: raw[k] for k in (*aliases, "weights", "cv_frame_visible", "dxf_flags") if k in raw})
        pairs.update(raw.get("flags", {}))
        if type(other.get("splineflags")) is int:
            other["cv_frame_visible"] = bool(other["splineflags"] & 2)
        for key in ("closed", "periodic", "rational"):
            bit = other.pop("closed_b" if key == "closed" else key, None)
            if type(bit) is int and bit in (0, 1):
                other[key] = bool(bit)
        if (other.get("scenario") == 2 and version in ("AC1027", "AC1032")
                and type(other.get("splineflags")) is int and "closed_b" not in original_keys
                and "closed" not in original_keys
                and len(other.get("fit_pts", [])) >= 3
                and not equal(other["fit_pts"][0], other["fit_pts"][-1])):
            other["closed"] = bool(other["splineflags"] & 4)
        ctrl = other.get("ctrl_pts", [])
        if ctrl and all(isinstance(v, dict) and "w" in v for v in ctrl):
            other["weights"] = [v["w"] for v in ctrl]
        elif any(isinstance(v, dict) and "w" in v for v in ctrl) or other.get("weighted") == 1:
            other.pop("weights", None)
        if ctrl and all(isinstance(v, dict) for v in ctrl):
            other["ctrl_pts"] = [[v[k] for k in "xyz"] for v in ctrl]
    if kind in ("TEXT", "ATTDEF", "ATTRIB") and len(other.get("ins_pt", [])) == 2:
        other = {**other, "ins_pt": [*other["ins_pt"], other.get("elevation", 0.0)]}
    if kind == "ATTRIB":
        pairs.update(tag=raw["tag"], text_value=raw["value"])
    if kind == "INSERT":
        pairs["scale"] = [raw[k + "_scale"] for k in "xyz"]
    if (
        kind == "MTEXT"
        and raw.get("dwg_x_direction") is not None
        and "x_axis_dir" in other
    ):
        # DWG carries a direction vector. Rotation is a derived display value.
        pairs.pop("rotation", None)
        pairs["dwg_x_direction"] = raw["dwg_x_direction"]
        names["dwg_x_direction"] = "x_axis_dir"
    if kind == "VIEWPORT":
        names["elevation"] = "ucs_elevation"
    result = {"identity": "same_type" if other["entity"] == kind else "same_family"}
    if kind == "LWPOLYLINE" and "flag" in other:
        # A stored flag plus an independent value can demonstrate that the
        # decoder export lacks a field. A numerical disagreement alone cannot.
        for field, mask in (("thickness", 2), ("elevation", 8), ("normal", 1),
                            ("constant_width", 4), ("widths", 32), ("vertexids", 1024)):
            if (other["flag"] & mask and other.get(names.get(field, field)) is not None
                    and field not in pairs):
                result[field] = "reader_missing"
    for k, value in pairs.items():
        flag = {"elevation": 8, "thickness": 2, "normal": 1, "constant_width": 4}.get(k)
        target = names.get(k, k)
        if (
            kind in ("TEXT", "ATTRIB", "ATTDEF")
            and k == "rotation"
            and target not in other
            and other.get("dataflags", 0) & 8
        ):
            result[k] = "omitted_in_file" if value == 0 else "default_review"
        elif (
            kind == "LWPOLYLINE"
            and k in ("widths", "vertexids")
            and "flag" in other
            and not (other["flag"] & {"widths": 32, "vertexids": 1024}[k])
            and not other.get(k)
        ):
            default = [0, 0] if k == "widths" else 0
            result[k] = "omitted_in_file" if all(equal(v, default) for v in value) else "default_review"
        elif (
            kind == "SPLINE"
            and other.get("scenario") == 1
            and k == "weights"
            and type(other.get("weighted")) is int and other["weighted"] == 0
            and ctrl and all(isinstance(v, dict) and "w" not in v for v in ctrl)
        ):
            result[k] = "omitted_in_file" if value == [] else "default_review"
        elif (
            kind == "SPLINE"
            and other.get("scenario") == 1
            and k in ("fit_points", "begin_tangent", "end_tangent", "fit_tolerance")
            and target not in other
        ):
            result[k] = (
                "control_only"
                if (not value or equal(value, [0.0, 0.0, 0.0]))
                else "derived_review"
            )
        elif (
            kind == "LWPOLYLINE" and k == "bulges"
            and "flag" in other
            and not (other["flag"] & 16)
            and not other.get("bulges")
        ):
            result[k] = (
                "omitted_in_file" if all(x == 0 for x in value) else "default_review"
            )
        elif (
            kind == "SPLINE"
            and other.get("scenario") == 2
            and k in ("control_points", "knots", "weights", "knot_tolerance", "control_tolerance")
            and target not in other
        ):
            result[k] = "fit_only" if not value else "derived_review"
        elif (
            kind == "LWPOLYLINE"
            and flag
            and "flag" in other
            and not (other["flag"] & flag)
        ):
            default = [0.0, 0.0, 1.0] if k == "normal" else 0.0
            result[k] = "omitted_in_file" if equal(value, default) else "default_review"
        elif target in other:
            result[k] = "agree" if equal(value, other[target]) else "reader_review"
        elif (kind == "POLYLINE" and other["entity"] == "POLYLINE_2D" and children and k == "vertexids"
              and version in ("AC1014", "AC1015", "AC1018", "AC1021")
              and all("id" not in v for v in children)):
            result[k] = "pre_2010_default" if all(equal(v, 0) for v in value) else "default_review"
        elif (kind == "SPLINE" and version in ("AC1014", "AC1015", "AC1018", "AC1021", "AC1024")
              and k in ("dwg_flags1", "cv_frame_visible", "knot_parameterization")
              and not {"splineflags", "knotparam"}.intersection(other)):
            default = False if k == "cv_frame_visible" else 0
            result[k] = "pre_2013_default" if equal(value, default) else "default_review"
        elif (kind == "SPLINE" and other.get("scenario") == 2 and k in ("rational", "periodic")
              and other.get("fit_pts") and k not in original_keys):
            result[k] = "fit_default" if value is False else "default_review"
        elif (kind == "SPLINE" and version in ("AC1014", "AC1015", "AC1018", "AC1021",
                                               "AC1024", "AC1027", "AC1032")
              and other.get("scenario") in (1, 2) and k in ("normal", "planar", "linear", "dxf_flags")):
            # Decoder-side defaults, not a proof about the curve's plane.
            default = {"normal": [0, 0, 1], "planar": False, "linear": False, "dxf_flags": 0}[k]
            result[k] = "decoder_default" if equal(value, default) else "default_review"
        else:
            result[k] = "unverified"
    return result


def compare_attribute(a, original, metadata):
    checks = compare(
        {"type": "ATTRIB", "entity": {"Attribute": a}},
        original,
    )
    tags = {}
    if checks.get("tag") == "reader_review" and a["is_multiline"]:
        dictionary = metadata.get(
            original.get("xdicobjhandle", [None])[-1], {}
        )
        xrecord = dictionary.get("items", {}).get("ACAD_MLATT", [None])[
            -1
        ]
        tags = {
            "stored": original["tag"],
            "decoded": a["tag"],
            "record": xrecord,
        }
        if [2, a["tag"]] in metadata.get(xrecord, {}).get(
            "xdata", []
        ) and original["tag"] == a["tag"] + "_001":
            checks["tag"] = "multiline_restored"
    return checks, tags


def inspect(drawing, raw, reader, out, edges, vertex_reader=None):
    d = raw / drawing.name
    doc = json.loads((d / "document.json").read_text())
    if not doc["stats"]["stream_completed"] or doc["truncated"]:
        raise ValueError("incomplete input")
    target = out / drawing.name
    target.mkdir()
    oracle = target / "reference.json"
    proc = subprocess.run(
        [reader, "-O", "JSON", "-o", oracle, drawing],
        check=False,
        capture_output=True,
        timeout=90,
    )
    (target / "reader.log").write_bytes(proc.stderr)
    if proc.returncode:
        raise ValueError((drawing.name, proc.returncode))
    refs = {}
    metadata = {}
    reference = json.loads(oracle.read_bytes())
    version = reference.get("FILEHEADER", {}).get("version")
    if vertex_reader and any(o.get("entity") == "VERTEX_2D" for o in reference["OBJECTS"]):
        widths = subprocess.run([vertex_reader, drawing], check=True, stdout=subprocess.PIPE, timeout=90)
        add_vertex_widths(reference, map(json.loads, widths.stdout.splitlines()))
        (target / "vertex-widths.jsonl").write_bytes(widths.stdout)
    classes = entity_classes(reference)
    for obj in reference["OBJECTS"]:
        if obj.get("object") in ("DICTIONARY", "XRECORD") and obj.get("handle"):
            metadata[obj["handle"][-1]] = obj
        if ("entity" in obj or obj.get("object") == "UNKNOWN_OBJ") and obj.get(
            "handle"
        ):
            handle = format(obj["handle"][-1], "X")
            if handle in refs:
                raise ValueError("duplicate reference handle")
            refs[handle] = obj
    vertices = {h: obj for h, obj in refs.items() if obj.get("entity") in ("VERTEX_2D", "VERTEX_3D")}
    counts = Counter()
    with (target / "fields.jsonl").open("x") as log:
        for e in rows(d / "entities.jsonl"):
            h = e["handle"]
            fields = compare(e, refs.pop(h, None), vertices, classes, version)
            counts.update(fields.values())
            counts["decoded"] += 1
            if e["type"] == "INSERT":
                for a in next(iter(e["entity"].values()))["attributes"]:
                    attr = format(a["common"]["handle"], "X")
                    original = refs.pop(attr, None)
                    checks, tags = compare_attribute(a, original, metadata)
                    counts.update(checks.values())
                    counts["attached_attributes"] += 1
                    print(
                        json.dumps(
                            {
                                "type": "ATTRIB",
                                "owner": h,
                                "handle": attr,
                                "tags": tags,
                                "fields": checks,
                            }
                        ),
                        file=log,
                    )
            for field, status in fields.items():
                if status == "omitted_in_file":
                    counts["omitted_" + field] += 1
            print(
                json.dumps({"handle": h, "type": e["type"], "fields": fields}), file=log
            )
    if counts["decoded"] != doc["stats"]["output_entities"]:
        raise ValueError("entity count")
    with (target / "reference_only.jsonl").open("x") as log:
        for h, obj in refs.items():
            if "entity" not in obj:
                counts["oracle_unclassified_objects"] += 1
                continue
            counts["reference_only_" + obj["entity"]] += 1
            print(json.dumps({"handle": h, "type": obj["entity"]}), file=log)
    scene = {}
    by_source = defaultdict(list)
    for row in rows(d / "scene.jsonl"):
        e = row["item"]
        scene[row["row"]] = e
        by_source[
            e["handle_hex"],
            tuple(e.get("insert_handle_path", [])),
            e["source_document_id"],
        ].append(row)
    # The public set has only one attached document. Reject additional
    # bindings instead of flattening unrelated external source handles.
    bindings = {"host": 0}
    for ins in doc["insertions"]:
        if ins.get("referenced_document_id") is not None:
            if (
                drawing.name != "new-office-layout-with-xref.dwg"
                or ins["referenced_document_id"] != 1
            ):
                raise ValueError("unverified drawing binding")
            bindings["Landscaping_REV1.dwg"] = 1
    with (target / "conversion.jsonl").open("x") as log:
        for s in rows(d / "instances.jsonl"):
            match = by_source[s["handle"], tuple(s["path"]), bindings[s["source"]]]
            status = "linked" if match else "no_scene_row"
            if s["type"] == "ATTDEF" and not match:
                status = "definition"
            if s["line_xyz"] and len(match) == 1:
                points = match[0]["item"]["points"]
                expected = [p[:2] for p in s["line_xyz"]]
                status = "xy_agree" if equal(points, expected) else "xy_review"
                if any(p[2] != 0 for p in s["line_xyz"]):
                    counts["line_z_in_source_only"] += 1
            if s["type"] == "SPLINE" and match and not any(m["spline"] for m in match):
                status = "spline_map_review"
            counts[status] += 1
            counts["visible"] += 1
            print(
                json.dumps(
                    {
                        "handle": s["handle"],
                        "source": s["source"],
                        "path": s["path"],
                        "type": s["type"],
                        "rows": [m["row"] for m in match],
                        "status": status,
                    }
                ),
                file=log,
            )
    for edge in edges:
        for c in edge["contributors"]:
            e = scene[c["row"]]
            if (c["handle"], c["path"], c["document"], c["type"]) != (
                e["handle_hex"],
                e.get("insert_handle_path", []),
                e["source_document_id"],
                e["etype"],
            ) or not 0 <= c["chord"] < len(e["points"]) - 1:
                raise ValueError(("source mismatch", c))
        counts["shared" if len(edge["rows"]) > 1 else "unique"] += 1
    counts["insertions"] = len(doc["insertions"])
    counts["missing_refs"] = len(doc["missing_refs"])
    counts["skipped_records"] = doc["stats"]["skipped_source_records"]
    return counts


def run(fixtures, raw, reader, lineage, out, vertex_reader=None):
    out.mkdir()
    edges = defaultdict(list)
    for edge in rows(lineage):
        edges[edge["sha256"]].append(edge)
    summary = {}
    total = Counter()
    for drawing in sorted(fixtures.rglob("*.dwg")):
        sha = hashlib.sha256(drawing.read_bytes()).hexdigest()
        counts = inspect(drawing, raw, reader, out, edges.pop(sha, []), vertex_reader)
        summary[drawing.name] = {"sha256": sha, "counts": counts}
        total.update(counts)
        print(drawing.name, counts["decoded"], counts["reader_review"], flush=True)
    if edges:
        raise ValueError("missing drawing")
    (out / "summary.json").write_text(
        json.dumps({"drawings": summary, "total": total}, indent=2)
    )
    print(total)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--vertex-reader", type=Path)
    for field in ("fixtures", "raw", "reader", "lineage", "out"):
        parser.add_argument(field, type=Path)
    run(**vars(parser.parse_args()))
