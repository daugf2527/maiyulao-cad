"""Storage flags, independently stored weights, and defaults must stay distinct."""

import pytest

from native_fields import field_states, projection_fields, scene_fields, scene_only, unique_records
from source_inventory import add_vertex_widths, compare, entity_classes
from instance_stages import compare_skips


def test_instance_skips_require_path_reason_and_multiplicity():
    item = dict(path=["A"], handle="B", type="ATTDEF", reason="attribute_hidden")
    scene = dict(node="scene.skip", data=item)
    draw = dict(node="render.skip", data=item)
    common, extra = compare_skips([scene, scene], [draw, draw])
    assert common.total() == 2 and not extra
    for change in [dict(path=["B"]), dict(reason="empty_text"), dict(handle="C")]:
        with pytest.raises(ValueError, match="skip mismatch"):
            compare_skips([scene], [dict(draw, data={**item, **change})])
    with pytest.raises(ValueError, match="skip mismatch"):
        compare_skips([scene, scene], [draw])


def test_projected_source_requires_owner_path_and_distinct_fragment():
    item = dict(source=0, path=["A"], handle="B", etype="3DSOLID", part="sat/1/0")
    row = dict(arc=None, representation=dict(kind="exploded", complete=False))
    link = (0, "B", ("A",), "3DSOLID")
    decoded = {"B": {}, "A": {"type": "INSERT", "entity": {"Insert": {
        "attributes": [{"common": {"handle": 11}}]}}}}
    checks = {"B": {"identity": "same_type"}}
    info = scene_only(row, item, link, decoded, checks)
    assert info["representation"] == dict(kind="exploded", complete=False, geometry="wire")
    with pytest.raises(ValueError, match="unverified scene representation"):
        scene_only(dict(row, representation=dict(kind="bounding_box")), item, link, decoded, checks)
    for change in (dict(path=["C"]), dict(source=1), dict(part=None)):
        with pytest.raises(ValueError):
            scene_only(row, {**item, **change}, link, decoded, checks)
    attr = dict(item, etype="ATTRIB", part=None)
    label = dict(representation=dict(kind="text_anchor"))
    assert scene_only(label, attr, None, decoded, checks)["owner"] == "A"
    with pytest.raises(ValueError, match="attribute"):
        scene_only(label, dict(attr, handle="C"), None, decoded, checks)


def test_first_difference_requires_independent_evidence():
    raw = {"vertices": []}
    rec = {"type": "LWPOLYLINE", "entity": {"LwPolyline": raw}}
    ref = {"entity": "LWPOLYLINE", "flag": 2, "thickness": 0.0}
    assert field_states({}, {}, compare(rec, ref))["thickness"] == ["reader_missing", "no_reader_value"]
    assert "thickness" not in compare(rec, {"entity": "LWPOLYLINE", "flag": 2})
    raw["thickness"] = 0.0
    for independent, scene, expected in [
        (ref, {}, ["agree", "conversion_missing"]),
        (ref, {"thickness": 1}, ["agree", "conversion_changed"]),
        (ref, {"thickness": False}, ["agree", "conversion_changed"]),
        (None, {"thickness": 0}, ["unverified", "preserved_zero"]),
        ({"entity": "LWPOLYLINE", "flag": 0}, {"thickness": 0}, ["omitted_in_file", "preserved_zero"]),
    ]:
        assert field_states({"thickness": 0.}, scene, compare(rec, independent))["thickness"] == expected


def test_sparse_fields_follow_indices_not_coordinates():
    geom = {"kind": "planar", "closed": False, "xy_bulge": [[1, 2, 0], [1, 2, 0]]}
    assert "widths" not in scene_fields(geom)
    value = {"index": 1, "widths": [3, 1], "vertex_id": 87}
    geom["attributes"] = {"vertex_overrides": [value]}
    fields = scene_fields(geom)
    assert fields["widths"] == [[0, 0], [3, 1]]
    assert fields["vertexids"] == [0, 87]
    for index in (-1, 1, 2, True):
        geom["attributes"]["vertex_overrides"] = [value, dict(value, index=index)]
        with pytest.raises(ValueError, match="vertex index"):
            scene_fields(geom)
    with pytest.raises(ValueError, match="ambiguous"):
        unique_records([{"handle": "45"}, {"handle": "45"}])


def test_optional_thickness_is_not_a_reported_zero():
    raw = {"vertices": [], "thickness": 0.0}
    rec = {"type": "LWPOLYLINE", "entity": {"LwPolyline": raw}}
    ref = {"entity": "LWPOLYLINE", "flag": 0, "bulges": [], "points": []}
    assert compare(rec, ref)["thickness"] == "omitted_in_file"
    assert compare(rec, {**ref, "flag": 2, "thickness": 0.0})["thickness"] == "agree"
    raw["thickness"] = 2.0
    assert compare(rec, ref)["thickness"] == "default_review"
    assert (
        compare(rec, {**ref, "flag": 2, "thickness": 1.0})["thickness"]
        == "reader_review"
    )


def test_weights_are_checked_separately():
    p = {"x": 1.0, "y": 4.0, "z": 3.0}
    src = {
        "type": "SPLINE",
        "entity": {"Spline": {"control_points": [p], "weights": [0.5]}},
    }
    check = compare(src, {"entity": "SPLINE", "ctrl_pts": [{**p, "w": 1.0}]})
    assert check["weights"] == "reader_review"
    assert check["control_points"] == "agree"


def test_unknown_oracle_does_not_establish_missing_source():
    src = {"type": "IMAGE", "entity": {"Image": {}}}
    assert compare(src, {"object": "UNKNOWN_OBJ"})["identity"] == "oracle_unknown"
    assert compare(src, None)["identity"] == "reader_only"


def test_fit_points_do_not_prove_original_knots():
    src = {"type": "SPLINE", "entity": {"Spline": {"knots": [], "control_points": []}}}
    assert compare(src, {"entity": "SPLINE", "scenario": 2})["knots"] == "fit_only"
    assert compare(src, {"entity": "SPLINE"})["knots"] == "unverified"


def test_class_identification_is_per_document_and_does_not_validate_fields():
    record = {"type": "ACAD_TABLE", "entity": {"Table": {}}}
    ref = {"object": "UNKNOWN_OBJ", "type": 523}
    cls = dict(number=523, dxfname="ACAD_TABLE", item_class_id=498)
    for entries in ([], [cls, cls], [dict(cls, item_class_id=499)], [dict(cls, number=524)]):
        assert compare(record, ref, classes=entity_classes({"CLASSES": entries})) == {
            "identity": "oracle_unknown"}
    assert compare(record, ref, classes=entity_classes({"CLASSES": [cls]})) == {
        "identity": "class_only"}


def test_spline_storage_and_missing_bits():
    p = dict(x=1, y=2, z=3)
    src = {"type": "SPLINE", "entity": {"Spline": dict(
        weights=[], flags=dict(closed=False, periodic=False, rational=True),
        knot_tolerance=0.1, control_tolerance=0.01, fit_tolerance=0.0)}}
    ref = dict(entity="SPLINE", scenario=1, weighted=0, ctrl_pts=[p, p],
               closed_b=0, rational=1, knot_tol=0.1, ctrl_tol=0.1)
    checks = compare(src, ref)
    assert checks["rational"] == checks["closed"] == checks["knot_tolerance"] == "agree"
    assert checks["periodic"] == "unverified"
    assert checks["weights"] == "omitted_in_file"
    assert checks["control_tolerance"] == "reader_review"
    assert checks["fit_tolerance"] == "control_only"
    for bit in (None, 2, "0"):
        assert compare(src, dict(ref, closed_b=bit))["closed"] == "unverified"
    for ctrl in ([p, p], [p, dict(p, w=1)]):
        assert compare(src, dict(ref, weighted=1, ctrl_pts=ctrl))["weights"] == "unverified"
    assert compare(src, dict(ref, weighted=None))["weights"] == "unverified"


def test_polyline_vertices_require_order_owner_and_type():
    vertices = [dict(handle=i, position=[i, 0, 2]) for i in (11, 12, 13)]
    record = dict(type="POLYLINE", handle="A", entity={"Polyline3D": dict(
        vertices=vertices, flags=dict(closed=False))})
    refs = {format(i, "X"): dict(entity="VERTEX_3D", ownerhandle=[10],
                                point=[i, 0, 2], nolinks=1) for i in (11, 12, 13)}
    ref = dict(entity="POLYLINE_3D", flag=0, vertex=[[11], [12], [13]])
    linked = dict(entity="POLYLINE_3D", flag=0, first_vertex=[11], last_vertex=[13])
    for parent in (ref, linked):
        assert compare(record, parent, refs)["vertices"] == "agree"
        assert compare(record, parent, {})["vertices"] == "unverified"
        for change in (dict(ownerhandle=[9]), dict(entity="VERTEX_2D")):
            with pytest.raises(ValueError, match="owner or type"):
                compare(record, parent, dict(refs, C=dict(refs["C"], **change)))
    with pytest.raises(ValueError, match="order"):
        compare(record, dict(ref, vertex=[[11], [13], [12]]), refs)
    with pytest.raises(ValueError, match="chain"):
        compare(record, linked, dict(refs, B=dict(refs["B"], nolinks=0, next_entity=[13])))


def test_point_missing_z_is_not_zero():
    src = dict(type="POINT", entity={"Point": dict(location=[1, 2, 0], x_axis_angle=23)})
    ref = dict(entity="POINT", x=1, y=2, x_ang=0)
    assert compare(src, ref)["location"] == "unverified"
    assert compare(src, ref)["x_axis_angle"] == "reader_review"
    assert compare(src, dict(ref, z=0, x_ang=23))["location"] == "agree"


def test_vertex_widths_are_bound_by_handle_not_export_order():
    refs = {format(i, "X"): {"handle": [i], "ownerhandle": [10], "entity": "VERTEX_2D"}
            for i in (11, 12)}
    raw = {"flags": {"bits": 0}, "start_width": 0, "end_width": 0, "vertices": [
        {"handle": i, "start_width": i, "end_width": 0, "id": 0,
         "location": {"x": i, "y": 0}, "bulge": 0} for i in (11, 12)
    ]}
    rec = {"type": "POLYLINE", "handle": "A", "entity": {"Polyline2D": raw}}
    parent = {"entity": "POLYLINE_2D", "vertex": [[11], [12]]}
    assert compare(rec, parent, refs, version="AC1021")["widths"] == "unverified"
    export = {"OBJECTS": list(refs.values())}
    add_vertex_widths(export, [(12, 12, 0), (11, 11, 0)])
    old = compare(rec, parent, refs, version="AC1021")
    assert old["widths"] == "agree" and old["vertexids"] == "pre_2010_default"
    assert compare(rec, parent, refs, version="AC1024")["vertexids"] == "unverified"
    raw["vertices"][0]["start_width"] = 12
    assert compare(rec, parent, refs)["widths"] == "reader_review"
    for bad in [[(11, 11, 0)], [(11, 11, 0)]*2, [(11, 12, 0), (12, 11, 0)]]:
        with pytest.raises(ValueError):
            add_vertex_widths(export, bad)


def test_spline_defaults_are_not_reader_agreement():
    raw = {"flags": {"closed": False, "rational": False, "planar": False},
           "normal": [0, 0, 1], "dwg_flags1": 0}
    rec = {"type": "SPLINE", "entity": {"Spline": raw}}
    other = {"entity": "SPLINE", "scenario": 2, "fit_pts": [[0, 0, 0], [1, 1, 0], [2, 0, 0]]}
    assert compare(rec, other)["dwg_flags1"] == "unverified"
    old = compare(rec, other, version="AC1021")
    assert old["dwg_flags1"] == "pre_2013_default"
    assert old["normal"] == old["planar"] == "decoder_default"
    assert old["closed"] == "unverified" and old["rational"] == "fit_default"
    assert compare(rec, other, version="AC1032")["dwg_flags1"] == "unverified"
    other["splineflags"] = 9
    assert compare(rec, other, version="AC1032")["closed"] == "agree"
    other["splineflags"] |= 4
    assert compare(rec, other, version="AC1032")["closed"] == "reader_review"
    raw["normal"] = [0, 1, 0]
    assert compare(rec, other, version="AC1032")["normal"] == "default_review"


def test_attribute_evidence_uses_child_and_preserves_uncertainty():
    child = dict(common={"handle": 12}, value="", thickness=0, invisible=False, normal=None)
    record = {"entity": {"Insert": {"attributes": [child], "thickness": 1}}}
    fields = projection_fields(record, {"text_value": "agree"}, "A", "C")
    assert fields["value"] == ["agree", "decoded_empty"]
    assert fields["invisible"] == ["unverified", "decoded"]
    assert fields["thickness"] == ["unverified", "decoded_zero"]
    assert fields["normal"] == ["unverified", "decoded_null"]
    with pytest.raises(ValueError):
        projection_fields(record, {}, "A", "B")
