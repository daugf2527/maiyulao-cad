"""Offline regressions for the Model-space round-trip audit."""

import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import pikepdf as pdf
from cad_compare import diff_parts, geometry_errors
from pdf_entity_audit import (
    attach_output_ids,
    binding_counts,
    cli,
    compare,
    origin_index,
    read_marks,
    reconcile,
)

UID = "00000000000000000000000000000001"
LINE = {"handle_hex": "A", "etype": "LINE", "closed": False, "length": 10, "area": 0}
RAW = {
    UID: {
        "handle": "A",
        "type": "LINE",
        "layer": "0",
        "layer_hidden": False,
        "layer_frozen": False,
    }
}
OUTER = "1" * 32
PLACED = {OUTER: {**RAW[UID], "handle": "B", "type": "INSERT"}}
NESTED = {
    "instance": UID,
    "kind": "LINE",
    "source_type": "LINE",
    "lineage_id": "2" * 32,
    "handle": "A",
    "layer": "Walls",
    "part_count": 1,
    "insert_handle_path": ["B", "C[1,0]"],
    "block_path": ["Floor", "Door"],
    "placements": [
        {"handle": "B", "lineage_id": OUTER, "block": "Floor", "row": 0, "col": 0},
        {"handle": "C", "lineage_id": "3" * 32, "block": "Door", "row": 1, "col": 0},
    ],
}
LEAF = {
    **LINE,
    "insert_handle_path": NESTED["insert_handle_path"],
    "block_path": NESTED["block_path"],
}


def output(part):
    return {
        **LINE,
        "handle_hex": str(part),
        "length": 5,
        "pdf_origin": {"instance": UID, "kind": "LINE", "part": part},
    }


def begin(part):
    return f"/MaiyulaoOriginV1 << /I /{UID} /K /LINE /P /{part:08x} >> BDC"


def parse(text):
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "source.pdf"
        with pdf.Pdf.new() as doc:
            page = doc.add_blank_page()
            page.Contents = doc.make_stream(text.encode("ascii"))
            doc.save(path)
        return read_marks(path)


class AuditTests(unittest.TestCase):
    def test_geometry_error_requires_the_same_original_and_keeps_units_separate(self):
        old = {"a": {"length": [5, 6], "area": [4, 1]}, "b": {"length": [8, 7]},
               "c": {"area": [4, 3]}, "d": {"length": [9, 8]}}
        new = {"a": {"length": [5, 2], "area": [4, 5]}, "b": {"length": [8, 9]},
               "c": {"area": [2, 2]}, "e": {"length": [9, 9]}}
        delta = diff_parts(*({"parts": {}, "geometry": data} for data in (old, new)))
        stats = geometry_errors(old, new, delta["geometry_changed"])
        length = stats["length"]
        self.assertEqual((length["unit"], length["largest_increase_id"]), ("mm", "a"))
        self.assertEqual((length["increase_sum"], length["equal_error"]), (2, 1))
        self.assertEqual(length["not_comparable"], ["d", "e"])
        area = stats["area"]
        self.assertEqual((area["unit"], area["improved"]), ("mm2", 1))
        self.assertEqual(area["not_comparable"], ["c"])
        self.assertIsNone(area["largest_increase_id"])

    @patch("pdf_entity_audit.subprocess.run")
    def test_compact_index_reply_is_not_a_generic_success(self, run):
        run.return_value.returncode = 0
        run.return_value.stdout = '{"instances":[]}'
        self.assertEqual(
            cli("cli", "query", "file", "--origin-index"), {"instances": []}
        )
        with self.assertRaises(ValueError):
            cli("cli", "query", "file")
        run.return_value.stdout = '{"instances":[],"ok":false}'
        with self.assertRaises(ValueError):
            cli("cli", "query", "file", "--origin-index")

    def test_returned_ids_are_distinct_from_source_ids(self):
        dest = [{**output(0), "handle_hex": "A"}]
        attach_output_ids(dest, {OUTER: RAW[UID]})
        marks, _ = parse(f"{begin(0)} 0 0 m 1 1 l S EMC")
        rows, _ = reconcile(RAW, [LINE], marks, dest, [1, 1])
        self.assertEqual(rows[0]["id"], UID)
        self.assertEqual(rows[0]["parts"][0]["outputs"][0]["lineage_id"], OUTER)
        with self.assertRaises(ValueError):
            attach_output_ids(dest, {OUTER: RAW[UID], **RAW})

    def test_same_leaf_handle_in_different_external_documents(self):
        marks, _ = parse(f"{begin(0)} 0 0 m 1 1 l S EMC")
        external = {**NESTED, "source_document_id": 2, "lineage_id": None}
        source = {**LEAF, "source_document_id": 2, "length": 12}
        rows, _ = reconcile(
            PLACED, [LEAF, source], marks, [output(0)], [1, 1], [external]
        )
        self.assertEqual(rows[0]["geometry"]["length"]["delta"], -7)
        rows, _ = reconcile(PLACED, [LEAF], marks, [output(0)], [1, 1], [external])
        self.assertNotIn("length", rows[0]["geometry"])

    def test_full_nested_path_excludes_siblings_and_top_level_handle(self):
        marks, _ = parse(f"{begin(0)} 0 0 m 1 1 l S EMC")
        other = {**LEAF, "insert_handle_path": ["B", "C[0,0]"], "length": 4}
        rows, _ = reconcile(
            PLACED, [LINE, other, LEAF], marks, [output(0)], [1, 1], [NESTED]
        )
        self.assertEqual(rows[0]["binding"], "nested")
        self.assertEqual(rows[0]["source_path"]["placements"][1]["row"], 1)
        self.assertEqual(rows[0]["geometry"]["length"]["delta"], -5)
        self.assertEqual(binding_counts(rows)["indexed_paint_outputs"], 1)
        self.assertEqual(binding_counts(rows)["nested_outputs"], 1)
        self.assertEqual(rows[1]["flags"], ["placement_container"])

    def test_ambiguous_run_or_foreign_owner_is_not_bound(self):
        marks, _ = parse(f"{begin(0)} 0 0 m 1 1 l S EMC")
        for owners, runs, state in [
            (PLACED, [NESTED, NESTED], "ambiguous"),
            (RAW, [NESTED], "ambiguous"),
            ({}, [NESTED], "unresolved"),
            ({OUTER: {**PLACED[OUTER], "handle": "F"}}, [NESTED], "unresolved"),
        ]:
            with self.subTest(state=state, owners=owners):
                rows, _ = reconcile(owners, [LEAF], marks, [output(0)], [1, 1], runs)
                self.assertIsNone(rows[0]["handle"])
                self.assertEqual(rows[0]["binding"], state)
                self.assertEqual(binding_counts(rows)[state + "_outputs"], 1)
                self.assertEqual(binding_counts(rows)["indexed_paint_outputs"], 0)
                self.assertNotIn("length", rows[0]["geometry"])

    def test_unmarked_runs_and_missing_fragments_are_separate(self):
        rows, _ = reconcile(PLACED, [LEAF], {}, [], [1, 1], [NESTED])
        self.assertEqual(rows[0]["flags"], ["indexed_without_mark"])
        self.assertEqual(binding_counts(rows)["nested_pdf_instances"], 0)
        marks, _ = parse(f"{begin(1)} 0 0 m 1 1 l S EMC")
        rows, _ = reconcile(PLACED, [LEAF], marks, [output(1)], [1, 1], [NESTED])
        self.assertIn("part_out_of_range", rows[0]["flags"])
        self.assertEqual(binding_counts(rows)["indexed_paint_outputs"], 0)
        rows, _ = reconcile(
            PLACED, [LEAF], marks, [output(1)], [1, 1], [{**NESTED, "part_count": 2}]
        )
        self.assertEqual(rows[0]["flags"], ["partial_pdf_marks"])
        self.assertEqual(binding_counts(rows)["indexed_paint_outputs"], 1)
        self.assertNotIn("length", rows[0]["geometry"])

    def test_matching_identity_alone_cannot_prove_geometry_or_paint(self):
        marks, _ = parse(f"{begin(0)} 0 0 m 1 1 l S EMC")
        returns = [output(0), {**output(0), "handle_hex": "E"}]
        rows, _ = reconcile(PLACED, [LEAF, LEAF], marks, returns, [1, 1], [NESTED])
        self.assertEqual(binding_counts(rows)["indexed_paint_outputs"], 2)
        self.assertEqual(binding_counts(rows)["nested_pdf_instances"], 1)
        self.assertNotIn("length", rows[0]["geometry"])
        wrong = {**NESTED, "kind": "ARC"}
        rows, _ = reconcile(PLACED, [LEAF], marks, returns, [1, 1], [wrong])
        self.assertIn("origin_kind_mismatch", rows[0]["flags"])
        self.assertEqual(binding_counts(rows)["indexed_paint_outputs"], 0)

    @patch("pdf_entity_audit.cli")
    @patch("pdf_entity_audit.subprocess.run")
    def test_legacy_index_fallback_requires_missing_option(self, run, cli):
        run.return_value.stdout = "--origin-index-extra"
        meta, index = origin_index("cli", "file", "v")
        self.assertIsNone(index)
        self.assertEqual(meta["mode"], "top_level_only")
        with self.assertRaises(ValueError):
            origin_index("cli", "file", "v", True)
        cli.assert_not_called()
        run.return_value.stdout = "  --origin-index\n"
        ok = {"layout": "Model", "snapshot_version": "v", "instances": [NESTED]}
        for changes in (
            {"snapshot_version": "u"},
            {"layout": "P"},
            {"truncated": True},
            {"total": 2},
        ):
            cli.return_value = {**ok, **changes}
            with self.assertRaises(ValueError):
                origin_index("cli", "file", "v")
        cli.return_value = ok.copy()
        self.assertEqual(origin_index("cli", "file", "v")[1], [NESTED])
        cli.side_effect = ValueError("read failed")
        with self.assertRaisesRegex(ValueError, "read failed"):
            origin_index("cli", "file", "v")

    def test_parts_are_not_duplicates(self):
        marks, free = parse(
            f"/OC /L1 BDC {begin(0)} /Span BMC 0 0 m 1 1 l S EMC EMC "
            f"{begin(1)} 1 1 m 2 2 l S EMC EMC 3 3 m 4 4 l S"
        )
        rows, extras = reconcile(RAW, [LINE], marks, [output(0), output(1)], [1, 1])
        self.assertEqual(free, {"S": 1})
        self.assertEqual(extras, [])
        self.assertEqual(rows[0]["flags"], [])
        self.assertEqual(rows[0]["geometry"]["length"]["delta"], 0)
        self.assertEqual(rows[0]["geometry"]["area"]["unavailable"], "open_geometry")

    def test_repeated_empty_and_missing_are_separate(self):
        marks, _ = parse(
            f"{begin(0)} EMC {begin(1)} 0 0 m 1 1 l S EMC {begin(1)} 0 0 m 1 1 l S EMC"
        )
        rows, extras = reconcile(RAW, [LINE], marks, [LINE], [1, 1])
        self.assertEqual(rows[0]["parts"][0]["issues"], ["empty_span"])
        self.assertEqual(
            rows[0]["parts"][1]["issues"], ["repeated_mark", "paint_not_imported"]
        )
        self.assertEqual(extras[0]["reason"], "no_origin")
        self.assertNotIn("length", rows[0]["geometry"])

    def test_multiple_outputs_and_foreign_placement_not_bound(self):
        marks, _ = parse(f"{begin(0)} 0 0 m 1 1 l S EMC")
        rows, _ = reconcile({}, [LINE], marks, [output(0), output(0)], [1, 1])
        self.assertEqual(
            rows[0]["flags"], ["multiple_outputs_for_part", "unresolved_instance"]
        )
        self.assertIsNone(rows[0]["handle"])
        rows, _ = reconcile(RAW, [LINE], {}, [], [1, 1])
        self.assertEqual(rows[0]["flags"], ["missing_pdf_mark"])

    def test_area_scales_as_square(self):
        circle = {**LINE, "etype": "CIRCLE", "closed": True, "area": 1}
        dest = {**circle, "area": 101, "length": 100}
        data = compare([circle], [dest], [10, 1], [])
        self.assertEqual(data["area"]["delta"], 1)
        self.assertEqual(data["length"]["delta"], 0)
        self.assertEqual(
            compare([circle], [dest], [None, 1], []), {"unavailable": "unknown_units"}
        )

    def test_damaged_markers_fail_closed(self):
        for text in (
            begin(0),
            f"{begin(0)} {begin(1)} EMC EMC",
            "EMC",
            f"{begin(0).replace(UID, '0' * 32)} EMC",
        ):
            with self.subTest(text=text), self.assertRaises(ValueError):
                parse(text)


if __name__ == "__main__":
    unittest.main()
