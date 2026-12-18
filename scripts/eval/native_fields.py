"""Join public source-audit exports and independent DWG reads by document and instance."""
import argparse
import hashlib
import json
from collections import Counter
from pathlib import Path

from source_inventory import (
    add_vertex_widths,
    compare,
    compare_attribute,
    entity_classes,
    equal,
    rows,
)


def decoded_fields(variant, raw):
    # Use decoder keys throughout, even when the compact scene groups fields.
    fields = {key: raw[key] for key in (
        "start", "end", "location", "normal", "thickness", "center", "radius",
        "start_angle", "end_angle", "major_axis", "minor_axis_ratio",
        "start_parameter", "end_parameter", "degree", "knots", "weights",
        "control_points", "fit_points", "begin_tangent", "end_tangent",
        "knot_parameterization", "dwg_scenario", "knot_tolerance",
        "control_tolerance", "fit_tolerance", "cv_frame_visible",
        "dwg_flags1", "dxf_flags", "is_closed", "plinegen", "elevation",
        "constant_width", "x_axis_angle",
    ) if key in raw}
    if variant == "Spline":
        fields.update(raw["flags"])
    elif variant in ("LwPolyline", "Polyline2D"):
        vertices = raw["vertices"]
        fields.update(
            points=[[v["location"]["x"], v["location"]["y"]] for v in vertices],
            bulges=[v["bulge"] for v in vertices],
            widths=[[v["start_width"], v["end_width"]] for v in vertices],
            vertexids=[v["vertex_id" if variant == "LwPolyline" else "id"] for v in vertices],
        )
        if variant == "Polyline2D":
            fields.update(is_closed=bool(raw["flags"]["bits"] & 1),
                          plinegen=bool(raw["flags"]["bits"] & 128),
                          default_widths=[raw["start_width"], raw["end_width"]])
    elif variant == "Polyline3D":
        fields = {"vertices": [v["position"] for v in raw["vertices"]],
                  "is_closed": raw["flags"]["closed"]}
    return fields


def scene_fields(geometry):
    kind = geometry["kind"]
    values = dict(geometry)
    if kind == "line":
        values["start"], values["end"] = geometry["ends"]
    elif kind == "circular":
        values["start_angle"], values["end_angle"] = geometry["angles"]
    elif kind == "ellipse":
        values["major_axis"] = geometry["major"]
        values["minor_axis_ratio"] = geometry["ratio"]
        values["start_parameter"], values["end_parameter"] = geometry["parameters"]
    elif kind == "spline":
        g = geometry["data"]
        values = {**g, **g["reader"]}
        values.update(control_points=g["controls"], fit_points=g["fit"],
                      knot_parameterization=g["parameterization"], dwg_scenario=g["scenario"])
        values["begin_tangent"], values["end_tangent"] = g["tangents"]
    elif kind in ("planar", "polyline"):
        values["is_closed"] = geometry["closed"]
        if kind == "planar":
            vertices = geometry["xy_bulge"]
            values["points"] = [p[:2] for p in vertices]
            values["bulges"] = [p[2] for p in vertices]
            attrs = geometry.get("attributes")
            if attrs is not None:
                values.update(attrs)
                overrides = {}
                for v in attrs["vertex_overrides"]:
                    index = v["index"]
                    if type(index) is not int or index in overrides or not 0 <= index < len(vertices):
                        raise ValueError("invalid sparse vertex index")
                    overrides[index] = v
                values["widths"] = [overrides[i]["widths"] if i in overrides else [0, 0]
                                    for i in range(len(vertices))]
                values["vertexids"] = [overrides[i]["vertex_id"] if i in overrides else 0
                                       for i in range(len(vertices))]
    return values


def field_states(decoded, scene, independent):
    result = {}
    for key, value in decoded.items():
        origin = independent.get(key, "unverified")
        if key not in scene:
            status = "conversion_missing"
        elif not equal(value, scene[key]):
            status = "conversion_changed"
        elif value is None:
            status = "decoded_null"
        elif not isinstance(value, bool) and value == 0:
            status = "preserved_zero"
        else:
            status = "preserved"
        result[key] = [origin, status]
    for key, origin in independent.items():
        if origin == "reader_missing" and key not in decoded:
            result[key] = [origin, "no_reader_value"]
    return result


def unique_records(records):
    found = {}
    for record in records:
        handle = record["handle"]
        if not handle or handle == "0" or handle in found:
            raise ValueError("missing or ambiguous handle")
        found[handle] = record
    return found


def read_source(raw, reference, name):
    decoded = unique_records(rows(raw / name / "entities.jsonl"))
    oracle = json.loads((reference / name / "reference.json").read_bytes())
    version = oracle.get("FILEHEADER", {}).get("version")
    widths = reference / name / "vertex-widths.jsonl"
    if widths.exists():
        add_vertex_widths(oracle, rows(widths))
    refs = unique_records(
        {**obj, "handle": format(obj["handle"][-1], "X")}
        for obj in oracle["OBJECTS"] if obj.get("handle")
        and ("entity" in obj or obj.get("object") == "UNKNOWN_OBJ")
    )
    classes = entity_classes(oracle)
    checks = {h: compare(record, refs.get(h), refs, classes, version) for h, record in decoded.items()}
    metadata = {o["handle"][-1]: o for o in oracle["OBJECTS"]
                if o.get("object") in ("DICTIONARY", "XRECORD") and o.get("handle")}
    for owner, record in decoded.items():
        if record["type"] != "INSERT":
            continue
        for attr in next(iter(record["entity"].values()))["attributes"]:
            handle = format(attr["common"]["handle"], "X")
            key = (owner, handle)
            if key in checks:
                raise ValueError("ambiguous attached attribute")
            checks[key], _ = compare_attribute(attr, refs.get(handle), metadata)
    return decoded, checks, oracle["HEADER"].get("INSUNITS")


DISPLAY_TYPES = {
    "exploded": {"3DSOLID", "BODY", "REGION", "SURFACE", "MLINE"},
    "table_cell": {"ACAD_TABLE_CELL"}, "table_extent": {"ACAD_TABLE"},
    "text_anchor": {"TEXT", "MTEXT", "ATTRIB", "ATTDEF"},
    "solid_corners": {"SOLID"}, "hatch_boundary": {"HATCH"},
    "mask_boundary": {"WIPEOUT"}, "infinite_line_anchor": {"RAY", "XLINE"},
    "leader": {"LEADER", "MULTILEADER"}, "shape_anchor": {"SHAPE"},
    "tolerance": {"TOLERANCE"}, "dimension": {"DIMENSION"},
    "bounding_box": {"3DFACE", "MESH", "IMAGE", "POLYFACE", "UNDERLAY"},
}


def scene_only(row, identity, link, decoded, checks):
    """Keep projection scope separate from independent decoder evidence."""
    path = identity["path"]
    handle = identity["handle"]
    kind = identity["etype"]
    info = row.get("representation") or {"kind": "unspecified"}
    if kind not in DISPLAY_TYPES.get(info["kind"], set()):
        raise ValueError(("unverified scene representation", kind, info))
    if kind == "ATTRIB" and link is None and path:
        owner = path[-1].split("[", 1)[0]
        parent = decoded.get(owner)
        if not parent or parent["type"] != "INSERT":
            raise ValueError("unbound attribute owner")
        attrs = next(iter(parent["entity"].values()))["attributes"]
        if sum(format(a["common"]["handle"], "X") == handle for a in attrs) != 1:
            raise ValueError("missing or duplicate attached attribute")
        return {"representation": info, "owner": owner, "binding": "attached_attribute"}
    if not link or link != (identity["source"], handle, tuple(path),
                             "ACAD_TABLE" if kind == "ACAD_TABLE_CELL" else kind):
        raise ValueError("unbound projected row")
    if handle not in decoded:
        raise ValueError("missing projected definition")
    if info["kind"] == "exploded":
        if not identity["part"] or type(info.get("complete")) is not bool:
            raise ValueError("missing projection evidence")
        info = dict(info, geometry="conic" if row["arc"] else "wire")
    return {"representation": info, "binding": "expanded_instance",
                "independent": checks[handle].get("identity", "unverified")}


def projection_fields(record, checks, owner, handle):
    """The decoder and the projected row have different schemas. No value inference."""
    raw = next(iter(record["entity"].values()))
    if owner is not None:
        raw, = (a for a in raw["attributes"] if format(a["common"]["handle"], "X") == handle)
    fields = {}
    for key, value in raw.items():
        if value is None:
            state = "decoded_null"
        elif type(value) in (float, int) and value == 0:
            state = "decoded_zero"
        elif isinstance(value, (list, dict, str)) and not value:
            state = "decoded_empty"
        else:
            state = "decoded"
        name = "text_value" if owner is not None and key == "value" else key
        fields[key] = [checks.get(name, "unverified"), state]
    return fields


def run(fixtures, raw, reference, output):
    manifest = json.loads((reference / "summary.json").read_text())["drawings"]
    files = list(fixtures.rglob("*.dwg"))
    if len(files) != len(manifest) or {p.name for p in files} != set(manifest):
        raise ValueError("fixture coverage")
    for p in files:
        if hashlib.sha256(p.read_bytes()).hexdigest() != manifest[p.name]["sha256"]:
            raise ValueError("fixture changed")
    counts, origins, conversions, kinds = Counter(), Counter(), Counter(), Counter()
    representations = Counter()
    projected_origins, projected_states = Counter(), Counter()
    with output.open("x") as log:
        for file in sorted(manifest):
            folder = raw / file
            doc = json.loads((folder / "document.json").read_text())
            if doc["truncated"] or not doc["stats"]["stream_completed"]:
                raise ValueError("incomplete document")
            documents = {0: read_source(raw, reference, file)}
            if len(documents[0][0]) != doc["stats"]["output_entities"]:
                raise ValueError("incomplete reader export")
            raw_units = documents[0][2]
            units = doc["units"]["insunits_code"]
            state = ("insufficient_evidence" if raw_units is None else
                     "disagreement" if raw_units != units else
                     "unitless" if units == 0 else "agree")
            counts["units_" + state] += 1
            print(json.dumps({"file": file, "sha256": manifest[file]["sha256"],
                                  "units": units, "independent_units": raw_units, "state": state}), file=log)
            if file == "new-office-layout-with-xref.dwg":
                documents[1] = read_source(raw, reference, "Landscaping_REV1.dwg")
            expected = Counter()
            links = {}
            projected = set()
            definitions = {}
            visible = 0
            for rec in rows(reference / file / "conversion.jsonl"):
                visible += 1
                if rec["status"] == "definition":
                    continue
                if rec["source"] not in ("host", "Landscaping_REV1.dwg"):
                    raise ValueError("unverified external binding")
                doc_id = 0 if rec["source"] == "host" else 1
                for index in rec["rows"]:
                    if index in links:
                        raise ValueError("duplicate instance binding")
                    links[index] = (doc_id, rec["handle"], tuple(rec["path"]), rec["type"])
                src = documents[doc_id][0][rec["handle"]]
                if decoded_variant(src) in ("Line", "Arc", "Circle", "Point", "Ellipse", "LwPolyline",
                                             "Spline", "Polyline2D", "Polyline3D"):
                    expected.update((doc_id, rec["handle"], tuple(rec["path"]), n) for n in rec["rows"])
                    if not rec["rows"]:
                        counts["no_scene_row"] += 1
            if visible != manifest[file]["counts"].get("visible", 0):
                raise ValueError("incomplete instance ledger")
            seen = Counter()
            for i, row in enumerate(rows(folder / "scene.jsonl")):
                if row["row"] != i:
                    raise ValueError("scene row order")
                item = row["item"]
                identity = {"file": file, "row": i, "source": item["source_document_id"],
                                "path": item.get("insert_handle_path", []), "handle": item["handle_hex"],
                                "etype": item["etype"], "part": item.get("sub_id")}
                counts["rows"] += 1
                link = links.pop(i, None)
                if item.get("occluded_by_wipeout"):
                    counts["occluded_by_wipeout"] += 1
                if row["spatial"] is None:
                    counts["no_native_record"] += 1
                    decoded, checks, _ = documents[identity["source"]]
                    detail = scene_only(row, identity, link, decoded, checks)
                    owner = detail.get("owner")
                    handle = identity["handle"]
                    key = (identity["source"], owner, handle)
                    if key not in definitions:
                        definition = checks[(owner, handle) if owner is not None else handle]
                        fields = projection_fields(decoded[owner or handle], definition, owner, handle)
                        for origin, state in fields.values():
                            projected_origins[origin] += 1
                            projected_states[state] += 1
                        definitions[key] = i
                        counts["projected_definitions"] += 1
                        detail["reader_fields"] = fields
                        detail["reader_identity"] = definition["identity"]
                    detail["definition_row"] = definitions[key]
                    key = (identity["source"], identity["handle"], tuple(identity["path"]),
                           identity["etype"], identity["part"])
                    if key in projected:
                        raise ValueError("ambiguous projected source")
                    projected.add(key)
                    info = detail["representation"]
                    representations[info["kind"]] += 1
                    counts[detail["binding"]] += 1
                    if "independent" in detail:
                        counts["identity_" + detail["independent"]] += 1
                    if "geometry" in info:
                        counts["projected_" + info["geometry"]] += 1
                        counts["incomplete_expansion"] += int(not info["complete"])
                    print(json.dumps(dict(**identity, status="no_native_record", **detail)), file=log)
                    continue
                decoded, checks, _ = documents[identity["source"]]
                source = decoded[identity["handle"]]
                if source["type"] != identity["etype"]:
                    raise ValueError("type mismatch")
                variant, obj = next(iter(source["entity"].items()))
                fields = field_states(decoded_fields(variant, obj),
                                      scene_fields(row["spatial"]["geometry"]),
                                      checks[identity["handle"]])
                seen[identity["source"], identity["handle"], tuple(identity["path"]), i] += 1
                counts["native"] += 1
                kinds[variant] += 1
                for origin, conversion in fields.values():
                    origins[origin] += 1
                    conversions[conversion] += 1
                print(json.dumps(dict(**identity, fields=fields)), file=log)
            if links:
                raise ValueError("incomplete scene export")
            counts["missing_native_rows"] += (expected - seen).total()
            counts["unbound_native_rows"] += (seen - expected).total()
    report = {"counts": counts, "kinds": kinds, "origins": origins, "conversions": conversions,
                  "representations": representations, "projected_origins": projected_origins,
                  "projected_states": projected_states}
    print(json.dumps(report, indent=2))
    if (representations["unspecified"] or representations["invalid_placement"]
            or conversions["conversion_missing"] or conversions["conversion_changed"]
            or counts["units_disagreement"] or origins["reader_missing"]
            or origins["reader_review"] or origins["default_review"] or origins["derived_review"]
            or any(projected_origins[k] for k in (
                "reader_missing", "reader_review", "default_review", "derived_review"))
            or counts["missing_native_rows"] or counts["unbound_native_rows"] or counts["no_scene_row"]):
        raise SystemExit(2)


def decoded_variant(record):
    return next(iter(record["entity"])) if record else None


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("fixtures", "raw", "reference", "output"):
        parser.add_argument(key, type=Path)
    run(**vars(parser.parse_args()))
