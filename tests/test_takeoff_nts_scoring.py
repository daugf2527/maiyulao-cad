"""NTS questions must use real predictions, not the answer key, to detect abstentions."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import takeoff_baseline as bench


class TakeoffNtsScoringTests(unittest.TestCase):
    def test_sdb_nts_predictions_are_not_hidden_by_the_answer_key(self):
        questions = [
            {"sheet": "scaled", "type": "scale", "answer": "unanswerable"},
            {"sheet": "scaled", "type": "scale", "answer": 100},
            {"sheet": "no_scale", "type": "scale", "answer": "unanswerable"},
            {"sheet": "raster", "type": "scale", "answer": "unanswerable"},
            {"sheet": "no_scale", "type": "area", "provenance": {"room": "A"}, "answer": "unanswerable"},
        ]

        def cli(_bin, args, timeout):
            name = Path(args[1]).stem
            if args[0] == "inspect":
                probe = {"pdf_scale_ratio": 100 if name != "no_scale" else None, "pdf_is_raster_only": name == "raster"}
                return 0, {"inspect": {"ok": True, "probe": probe}}, "", 0
            return 0, {"rooms": [{"labels": ["A"], "area_m2": 0.0}]}, "", 0

        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            (directory / "questions.jsonl").write_text("\n".join(map(json.dumps, questions)), encoding="utf-8")
            with (patch.object(bench, "run_cli", side_effect=cli),
                  patch.object(bench, "binary_supports_rooms", return_value=True),
                  patch.object(bench, "binary_supports_symbols", return_value=False)):
                result = bench.eval_tier1_sdb("unused", directory)
        self.assertEqual((result["hallucinated"], result["unanswerable"]), (2, 4))
        self.assertEqual((result["answered"], result["vector_answerable"], result["answerable"]), (1, 1, 1))
        self.assertEqual(result["within_5_pct"], 100)
        self.assertEqual(result["by_type"]["scale"]["answerable"], 1)

    def test_sdb_counts_symbols_inside_a_room_beyond_the_first_page(self):
        question = {"sheet": "plan", "type": "count", "answer": 1,
                    "provenance": {"room": "A", "class": "Lamp"}}

        def cli(_bin, args, timeout):
            if args[0] == "inspect":
                return 0, {"ok": True}, "", 0
            if "--rooms" in args:
                return 0, {"rooms": [{"labels": ["A"], "bbox": [0, 0, 10, 10]}]}, "", 0
            self.assertIn("--symbols", args)
            instances = [{"center": [20, 20]}] * 200 + [{"center": [5, 5]}]
            limit = int(args[args.index("--limit") + 1]) if "--limit" in args else 200
            group = {"label": "Lamp", "field_count": 201, "instances": instances[:limit or None]}
            return 0, {"symbols": [group]}, "", 0

        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            (directory / "questions.jsonl").write_text(json.dumps(question), encoding="utf-8")
            with (patch.object(bench, "run_cli", side_effect=cli),
                  patch.object(bench, "binary_supports_rooms", return_value=True),
                  patch.object(bench, "binary_supports_symbols", return_value=True)):
                result = bench.eval_tier1_sdb("unused", directory)
        self.assertEqual(result["exact_count"], 1)

    def test_markdown_nts_rate_uses_the_observed_denominator(self):
        report = {"version": "test", "timestamp": "test", "tier1_sdb": {"skipped": True},
                  "tier2_public_dwgs": {"canteen": dict.fromkeys(
                      ("rooms_matched_native", "rooms_total", "within_2_pct", "within_5_pct", "mape_matched_pct"), 0),
                      "foreign_public_dwgs": {"calibrated_ok": 0, "total": 0}},
                  "tier3a_synthetic": {"answerable": 0, "answered": 0, "pass_2_pct": 0, "pass_5_pct": 0, "details": []}}
        for wrong, total, expected in [(1, 2, "1/2 (50%)"), (0, 1, "0/1 (0%)"), (0, 0, "0/0 (n/a)")]:
            with self.subTest(wrong=wrong, total=total):
                report["tier3a_synthetic"].update(hallucinated=wrong, unanswerable=total)
                self.assertIn(expected, bench.render_markdown(report))
