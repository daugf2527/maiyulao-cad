"""Offline regressions for the Model-space round-trip audit."""

import tempfile
import unittest
from pathlib import Path

import pikepdf as pdf
from pdf_entity_audit import compare, read_marks, reconcile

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
