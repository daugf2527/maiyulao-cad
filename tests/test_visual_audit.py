"""Synthetic unit tests for scripts/ci/visual_audit.py (no proprietary drawings required)."""

from __future__ import annotations

import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "scripts", "ci"))
import visual_audit as va  # noqa: E402


class VisualAuditTests(unittest.TestCase):
    def test_detects_overflow_wide_line_giant_text_dup_and_alignment(self) -> None:
        ref = {
            "image_width": 1000,
            "image_height": 600,
            "labels": [
                {"handle": "R1", "text": "PLAN TITLE VIEW", "height_px": 10.0, "pixel_bbox": [400.0, 20.0, 520.0, 30.0]},
                {"handle": "R2", "text": "PY", "height_px": 8.0, "pixel_bbox": [100.0, 100.0, 120.0, 108.0]},
                {"handle": "R3", "text": "Ø610", "height_px": 8.0, "pixel_bbox": [122.0, 100.0, 150.0, 108.0]},
                {"handle": "R4", "text": "NORMAL", "height_px": 8.0, "pixel_bbox": [200.0, 200.0, 260.0, 208.0]},
            ],
        }
        orig = {
            "image_width": 1000,
            "image_height": 600,
            "labels": [
                # Shifted right by 60px (half of 120px width) => CENTER_VS_LEFT
                {"handle": "O1", "text": "PLAN TITLE VIEW", "height_px": 10.0, "pixel_bbox": [460.0, 20.0, 580.0, 30.0]},
                # Combined label matching split ref tokens PY + Ø610
                {"handle": "O2", "text": "PY %%C610", "height_px": 8.0, "pixel_bbox": [100.0, 100.0, 150.0, 108.0]},
                # Duplicate overlapping labels
                {"handle": "O3A", "text": "NORMAL", "height_px": 8.0, "pixel_bbox": [200.0, 200.0, 260.0, 208.0]},
                {"handle": "O3B", "text": "NORMAL", "height_px": 8.0, "pixel_bbox": [200.0, 200.0, 260.0, 208.0]},
                # Giant text + right-edge overflow + wide unwrapped line
                {"handle": "O4", "text": "HUGE", "height_px": 60.0, "pixel_bbox": [10.0, 300.0, 100.0, 360.0]},
                {"handle": "O5", "text": "LONG UNWRAPPED ANNOTATION LINE EXCEEDING RIGHT EDGE", "height_px": 8.0, "pixel_bbox": [700.0, 400.0, 1000.0, 408.0]},
            ],
        }
        report = va.audit_labels_data(orig, ref)
        codes = {iss["code"] for iss in report["issues"]}
        self.assertIn("GIANT_TEXT", codes)
        self.assertIn("RIGHT_EDGE_OVERFLOW", codes)
        self.assertIn("WIDE_UNWRAPPED_LINE", codes)
        self.assertIn("DUPLICATE_LABELS", codes)
        self.assertIn("ALIGNMENT_DRIFT", codes)
        # Token recall catches intact "PY %%C610" vs exploded "PY" + "Ø610".
        self.assertGreater(report["text_diff"]["token_recall"], report["text_diff"]["recall"])

    def test_clean_pair_passes_strict_cli(self) -> None:
        clean = {
            "image_width": 800,
            "image_height": 600,
            "labels": [
                {"handle": "A1", "text": "NOTE A", "height_px": 10.0, "pixel_bbox": [50.0, 50.0, 110.0, 60.0]},
                {"handle": "A2", "text": "NOTE B", "height_px": 10.0, "pixel_bbox": [50.0, 80.0, 110.0, 90.0]},
            ],
        }
        with tempfile.TemporaryDirectory() as tmp:
            orig_p = os.path.join(tmp, "orig.json")
            ref_p = os.path.join(tmp, "ref.json")
            with open(orig_p, "w", encoding="utf-8") as fh:
                json.dump(clean, fh)
            with open(ref_p, "w", encoding="utf-8") as fh:
                json.dump(clean, fh)
            rc = va.main(["audit-labels", "--orig", orig_p, "--ref", ref_p, "--strict"])
            self.assertEqual(rc, 0)

    def test_negative_clean_single_drawing_no_false_positives(self) -> None:
        # Normal math expression / identifier text must not trigger false duplicates or drift.
        single = {
            "image_width": 1000,
            "image_height": 800,
            "labels": [
                {"handle": "H1", "text": "2^16 A-1 M-20", "height_px": 10.0, "pixel_bbox": [50.0, 50.0, 140.0, 60.0]},
                {"handle": "H2", "text": "10^12 DN100", "height_px": 10.0, "pixel_bbox": [50.0, 90.0, 140.0, 100.0]},
            ],
        }
        report = va.audit_labels_data(single, None)
        self.assertEqual(report["issue_count"], 0)


if __name__ == "__main__":
    unittest.main()
