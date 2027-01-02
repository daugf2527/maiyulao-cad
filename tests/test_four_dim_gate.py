"""Unit tests (with negative falsification cases) for the 4-state honest ledger, 8x8 grid parity & sampler."""
from __future__ import annotations

import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

from PIL import Image, ImageDraw

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "scripts" / "eval"))

from edit_fidelity_spike import ATTR_VALUE
from four_dim_draw_suite import (
    _BIDIR_STEP3_ADDS,
    _STRICT_EDIT_ADDS,
    _check_apartment_move,
    _check_block_attributes,
    _eval_bricscad_reactor_and_pingpong,
    _eval_corpus_strict_edits,
)
from four_dim_gate import evaluate_ratchet, observed_limits, read_limits, structure_summary_lines
from four_dim_takeoff_pdf_suite import _check_canteen_dimensions, _eval_corpus_pdf_roundtrip_fidelity
from four_dim_metrics import (
    CorpusItem,
    OdaDxfAuditError,
    Tally,
    added_handles_from_receipt,
    classify_cad_file,
    discover_tiered_corpus,
    line_art_similarity,
    oda_strict_compare_pair,
    run_eval,
)


class TestReforgedFourDimGate(unittest.TestCase):
    def test_honest_4state_ledger_never_counts_refused_or_diff_as_pass(self) -> None:
        t = Tally()
        t.record("strict_pass", "a")
        t.record("strict_pass", "b")
        t.record("diff", "c", drift="370_lineweight")
        t.record("refused", "d", guard="ACAD_TABLESTYLE")
        d = t.to_dict()
        self.assertEqual(d["total"], 4)
        self.assertEqual(d["strict_pass"], 2)
        self.assertEqual(d["strict_rate"], 0.5)

        # Ratchet passes at floor=2 with fail=0, fails if floor=3 or if any fail=1 occurs
        ok_at_2, _ = evaluate_ratchet({"draw": {"tally": d}}, {"draw": 2})
        self.assertTrue(ok_at_2)
        ok_at_3, _ = evaluate_ratchet({"draw": {"tally": d}}, {"draw": 3})
        self.assertFalse(ok_at_3)

        t.record("fail", "e", reason="corrupt")
        ok_with_fail, _ = evaluate_ratchet({"draw": {"tally": t.to_dict()}}, {"draw": 1})
        self.assertFalse(ok_with_fail)

    def test_hard_failures_are_never_truncated_out_of_the_report(self) -> None:
        t = Tally()
        for i in range(40):
            t.record("diff", f"soft_{i}")
        t.record("fail", "late_hard_failure", error="EMPTY_DRAWING")
        d = t.to_dict(keep_non_pass_limit=25)
        self.assertEqual(d["fail"], 1)
        self.assertEqual([r["id"] for r in d["fail_samples"]], ["late_hard_failure"])
        self.assertEqual(d["non_pass_samples"][0]["id"], "late_hard_failure")
        self.assertEqual(len(d["non_pass_samples"]), 25)

    def test_regression_cannot_hide_behind_a_new_strict_pass(self) -> None:
        tally = Tally()
        tally.record("strict_pass", "base")
        dims = {"draw": {"tally": tally.to_dict()}}
        floors, limits = observed_limits(dims)
        for bucket in ("diff", "refused"):
            with self.subTest(bucket=bucket):
                extra = Tally()
                extra.record("strict_pass", "base")
                extra.record("strict_pass", "new")
                extra.record(bucket, "regressed")
                ok, rows = evaluate_ratchet({"draw": {"tally": extra.to_dict()}}, floors, limits)
                self.assertFalse(ok)
                self.assertEqual(rows["draw"]["excess"][bucket], 1)

    def test_move_checks_target_delta_and_untouched_rows_in_any_order(self) -> None:
        circle = {"etype": "CIRCLE", "handle_hex": "A", "bbox": [0, 0, 10, 10]}
        line = {"etype": "LINE", "handle_hex": "B"}
        original = [circle, line, line]
        moved = {**circle, "bbox": [250, 100, 260, 110]}
        for edited, status in (([line, moved, line], "strict_pass"), (original, "diff"),
                               ([moved, line], "diff"), ([moved, line, circle], "diff")):
            with self.subTest(edited=edited):
                cli = Mock()
                cli.edit.return_value = (True, None)
                runner = Mock(side_effect=[
                    (0, {"entities": rows, "snapshot_version": str(i)}, "")
                    for i, rows in enumerate([original, edited, original[::-1]])
                ])
                tally = Tally()
                _check_apartment_move(cli, runner, Path("base.dwg"), tally)
                self.assertEqual(tally.records[0]["status"], status)
                self.assertEqual([call.args[2]["delta"] for call in cli.edit.call_args_list],
                                 [[250, 100], [-250, -100]])

    def test_block_edit_requires_exactly_one_change_and_all_other_instances(self) -> None:
        block = {"handle_hex": "A", "insert_handle_path": ["A"], "is_dynamic_block": True,
                 "attribs": {"ID": "old", "NAME": "keep"}, "bbox": [0, 0, 2, 2]}
        edited = {**block, "attribs": {"ID": ATTR_VALUE, "NAME": "keep"}, "bbox": [0, 0, 3, 2]}
        other = {**block, "handle_hex": "B", "insert_handle_path": ["B"]}
        nested = {**other, "insert_handle_path": ["A", "B"]}
        original = [block, other, nested, nested]
        second = {**other, "attribs": edited["attribs"]}
        for rows, status in (
            ([nested, edited, nested, other], "strict_pass"),
            ([edited, nested, nested], "diff"),
            ([edited, other, nested], "diff"),
            ([edited, other, nested, other], "diff"),
            ([edited, other, nested, nested, nested], "diff"),
            ([edited, other, nested, {**nested, "insert_handle_path": ["C", "B"]}], "diff"),
            ([{**edited, "attribs": {"ID": ATTR_VALUE}}, other, nested, nested], "diff"),
            ([{**edited, "bbox": [3, 0, 0, 2]}, other, nested, nested], "diff"),
            (None, "fail"),
            ([], "diff"),
            ("refused", "refused"),
        ):
            with self.subTest(rows=rows), tempfile.TemporaryDirectory() as tmp:
                base = Path(tmp) / "source.dwg"
                base.touch()
                cli = Mock()
                cli.query.side_effect = [(original, "snap", None), (rows, None, None),
                                         ([block, second, nested, nested], None, None)]

                def edit(_source, _snap, _op, target, _handle):
                    if rows == "refused":
                        return False, "cannot edit"
                    target.touch()
                    return True, None

                cli.edit.side_effect = edit
                tally = Tally()
                _check_block_attributes(cli, base, Path(tmp), tally, dynamic_mode="pr")
                self.assertEqual(tally.records[0]["status"], status)

    def test_canteen_reopen_requires_all_labels_with_multiplicity(self) -> None:
        before = ["3010"] * 27 + ["2600"]
        for after, expected in ((before[::-1], "strict_pass"), (before[:-2], "fail"),
                                (["3010"] * 28, "fail")):
            with self.subTest(after=after), tempfile.TemporaryDirectory() as tmp:
                def runner(_args):
                    return 0, {"result": {"before": before, "after": after, "recovered": len(after)}}, None

                tally = Tally()
                _check_canteen_dimensions(runner, REPO_ROOT, Path(tmp), tally)
                self.assertEqual(tally.records[0]["status"], expected)

    def test_structure_matrix_is_reported_without_touching_the_tally(self) -> None:
        # #920: the matrix runs even when the visual roundtrip is skipped, and never scores.
        block = {"block_name": "VALVE", "insert_handle_path": ["A"], "attribs": {}}
        rows = {"INSERT": [block, {**block, "insert_handle_path": ["B"]}], "DIMENSION": []}

        def runner(args):
            if args[0] == "query":
                kind = args[args.index("--type") + 1]
                key = "instances" if kind == "INSERT" else "entities"
                return 0, {key: rows[kind], "next_offset": None, "truncated": False}, ""
            if args[0] in ("render", "import-pdf"):
                Path(args[args.index("-o") + 1]).write_bytes(b"x")
                return 0, {"mode": "recover", "page": 1, "use_source_identity": True, "source_entities": 2}, ""
            if args[0] == "eval":
                return 0, {"result": {}}, ""
            return 0, {}, ""  # inspect: no visible entities, so the visual roundtrip is skipped

        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "valves.dwg"
            src.touch()
            tally = Tally()
            item = CorpusItem(src, "valves.dwg", ".dwg", "AC1032", "tier1_core", 1)
            found = _eval_corpus_pdf_roundtrip_fidelity(runner, [item], lambda _p: 0, Path(tmp) / "w", tally)
        self.assertEqual(tally.total, 0)
        self.assertEqual([r["id"] for r in found], ["valves.dwg"])
        cells = found[0]["variants"]
        self.assertTrue(cells["cli_default"]["equivalent"])
        self.assertIn("no import result", cells["visual"]["error"])

    def test_structure_ledger_lines_show_rows_that_failed_outright(self) -> None:
        zero = {"samples": 0, "equivalent": 0, "identity_available": 0, "errors": 0, "row_errors": 0,
                "mismatch": {"sharing": 0}}
        self.assertEqual(structure_summary_lines({"visual": zero}), [])
        # Legacy summaries without `row_errors` keep working.
        self.assertEqual(structure_summary_lines({"visual": {k: v for k, v in zero.items() if k != "row_errors"}}), [])
        failed = structure_summary_lines({"visual": {**zero, "row_errors": 3}})
        self.assertEqual(len(failed), 1)
        self.assertIn("整行失败 3", failed[0])
        self.assertIn("结构等价 0/0", failed[0])
        mixed = structure_summary_lines({"cli_default": {**zero, "samples": 4, "equivalent": 2, "errors": 1,
                                                          "row_errors": 1, "mismatch": {"sharing": 1}}})
        self.assertIn("结构等价 2/4", mixed[0])
        self.assertIn("出错 1 (整行失败 1)", mixed[0])
        self.assertIn("sharing=1", mixed[0])

    def test_structure_recovery_never_enters_the_ratchet(self) -> None:
        tally = {"strict_pass": 1, "diff": 0, "refused": 0}
        dims = {"pdf-dwg": {"tally": tally, "structure_recovery": {"summary": {"visual": {"samples": 9}}}}}
        self.assertEqual(observed_limits(dims), ({"pdf-dwg": 1}, {"pdf-dwg": {"diff": 0, "refused": 0}}))

    def test_baseline_schema_compatibility(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "limits.json"
            path.write_text('{"ratchet_floors":{"draw":1}}')
            self.assertEqual(read_limits(path), ({"draw": 1}, {}))
            path.write_text('{"schema":2,"ratchet_floors":{"draw":1}}')
            with self.assertRaises(ValueError):
                read_limits(path)

    def test_eval_preserves_error_code_and_diagnostics_without_result(self) -> None:
        runner = Mock(return_value=(124, {}, "timeout"))
        self.assertEqual(run_eval(runner, Path("work dir"), "return 0"), (124, {}, "timeout"))
        runner.assert_called_once_with(["eval", "--workspace", "work dir", "--json", "--code", "return 0"])

    def test_blank_image_parity_and_asymmetric_ink_ratios(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            blank, ink = Path(tmp) / "blank.png", Path(tmp) / "ink.png"
            Image.new("L", (16, 16), 255).save(blank)
            Image.new("L", (16, 16), 0).save(ink)
            for cand, ref, ratio, score in ((blank, blank, 1, 1), (blank, ink, 0, 0), (ink, blank, float("inf"), 0)):
                sim = line_art_similarity(cand, ref, canvas_px=16)
                self.assertEqual(sim["ink_ratio"], ratio)
                self.assertEqual([sim[k] for k in ("precision_tol", "recall_tol", "f1_tol")], [score] * 3)
                self.assertEqual(sim["symmetric_chamfer_px"], 0 if score else 16)

    def test_8x8_grid_catches_nyquist_vanished_hatch_and_off_layer_leak(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            ref = Path(td) / "ref.png"
            vanished = Path(td) / "vanished.png"
            leaked = Path(td) / "leaked.png"

            im_ref = Image.new("L", (400, 400), color=255)
            dr = ImageDraw.Draw(im_ref)
            dr.rectangle([20, 20, 180, 180], outline=0, width=2)
            # Dense hatched region in top-left quadrant
            for y in range(25, 175, 4):
                dr.line([(25, y), (175, y)], fill=0, width=1)
            im_ref.save(ref)

            # Simulate Nyquist failure: top-left hatch completely vanishes (only empty border left)
            im_van = Image.new("L", (400, 400), color=255)
            ImageDraw.Draw(im_van).rectangle([20, 20, 180, 180], outline=0, width=2)
            im_van.save(vanished)
            sim_van = line_art_similarity(vanished, ref, tol_px=2.5, canvas_px=400)
            self.assertGreater(sim_van["vanished_ink_cells"], 0)
            self.assertLess(sim_van["recall_tol"], 0.60)

            # Simulate OFF-layer leak: bottom-right quadrant (empty in ref) gets spurious leaked geometry
            im_leak = im_ref.copy()
            dl = ImageDraw.Draw(im_leak)
            for y in range(250, 380, 4):
                dl.line([(250, y), (380, y)], fill=0, width=2)
            im_leak.save(leaked)
            sim_leak = line_art_similarity(leaked, ref, tol_px=2.5, canvas_px=400)
            self.assertGreater(sim_leak["leaked_ink_cells"], 0)

    def test_oda_comparison_ignores_the_handles_of_exported_round_trip_data(self) -> None:
        """An edit adds objects, which moves the handles the DXF export gives to its own ones (#802)."""
        def pairs(*tags: object) -> str:
            return "".join(f"{code}\n{value}\n" for code, value in zip(tags[::2], tags[1::2]))

        def export(path: Path, first: int, dictionary: str = "", key: str = "", added: str = "") -> Path:
            made, record, content = (f"{first + i:X}" for i in range(3))
            path.write_text(
                pairs(0, "SECTION", 2, "TABLES", 0, "LAYER", 5, "10", 2, "0", 0, "ENDSEC")
                + pairs(0, "SECTION", 2, "ENTITIES", 0, "ACAD_TABLE", 5, "528")
                + pairs(102, "{ACAD_XDICTIONARY", 360, dictionary or made, 102, "}", 330, "1F")
                + pairs(100, "AcDbEntity", 8, "0", 0, "ENDSEC", 0, "SECTION", 2, "OBJECTS")
                + added
                + pairs(0, "DICTIONARY", 5, "700", 330, "528", 100, "AcDbDictionary", 3, "NOTES", 360, "701")
                + pairs(0, "DICTIONARY", 5, made, 330, "528", 100, "AcDbDictionary")
                + (pairs(3, key, 360, "702") if key else "")
                + pairs(3, "ACAD_XREC_ROUNDTRIP", 360, record)
                + pairs(0, "XRECORD", 5, record, 102, "{ACAD_REACTORS", 330, made, 102, "}", 330, made)
                + pairs(100, "AcDbXrecord", 360, content)
                + pairs(0, "TABLECONTENT", 5, content, 330, record, 100, "AcDbLinkedData")
                + pairs(0, "ENDSEC", 0, "EOF"),
                encoding="utf-8",
            )
            return path

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            before = export(root / "before.dxf", 0xE8F)
            history = pairs(0, "XRECORD", 5, "E8F", 330, "C", 100, "AcDbXrecord", 1, "history")
            after = oda_strict_compare_pair(before, export(root / "after.dxf", 0xE90, added=history), set())
            self.assertTrue(after["strict_clean"], after)
            self.assertEqual(after["shared_handles_checked"], 3)
            for change in ({"dictionary": "700"}, {"key": "ACAD_MLATT"}):
                with self.subTest(change=change):
                    other = oda_strict_compare_pair(before, export(root / "other.dxf", 0xE8F, **change), set())
                    self.assertEqual((other["strict_clean"], other["code_360_dict_drift"]), (False, 1))

    def test_oda_comparison_skips_the_objects_the_export_moved_past_added_entities_1306(self) -> None:
        """Added entities take the handles the export gave its own objects, which then move (#1306)."""
        def pairs(*tags: object) -> str:
            return "".join(f"{code}\n{value}\n" for code, value in zip(tags[::2], tags[1::2]))

        def export(
            path: Path,
            first: int,
            *,
            added: bool = False,
            layer: str = "0",
            points_at: int | str = 0,
            circle_data: bool = False,
            stray: bool = False,
            lineage: str = "",
            journal: str = "",
            nod: bool = False,
            lineage_code: int = 350,
            nod_handle: str = "C",
        ) -> Path:
            made = [f"{first + i:X}" for i in range(5)]
            notes, record, spare, other, circle_notes = made
            target = points_at if isinstance(points_at, str) else made[points_at]
            entities = pairs(0, "LINE", 5, "50", 102, "{ACAD_XDICTIONARY", 360, target, 102, "}")
            entities += pairs(330, "1F", 100, "AcDbEntity", 8, layer)
            if added:
                entities += pairs(0, "CIRCLE", 5, "100", 330, "1F", 100, "AcDbEntity", 8, "0")
                entities += pairs(0, "LINE", 5, "101", 330, "1F", 100, "AcDbEntity", 8, "0")
            if stray:
                # An object of the source DWG past the first added handle keeps its handle.
                entities += pairs(0, "POINT", 5, "110", 330, "1F", 100, "AcDbEntity", 8, "0")
            path.write_text(
                pairs(0, "SECTION", 2, "TABLES", 0, "LAYER", 5, "10", 2, "0", 0, "ENDSEC")
                + pairs(0, "SECTION", 2, "ENTITIES")
                + entities
                + pairs(0, "ENDSEC", 0, "SECTION", 2, "OBJECTS")
                # The named objects dictionary lists its records, the export's own among them, and gains the
                # journal's key when the edit adds one.
                + (
                    pairs(0, "DICTIONARY", 5, nod_handle, 330, "0", 100, "AcDbDictionary", 281, 1, 3, "ACAD_GROUP", 350, "D")
                    + pairs(3, "ACAD_SCALELIST", 350, other, 3, "SPARE", 350, spare)
                    + (pairs(3, "MAIYULAO_LINEAGE_V1", lineage_code, lineage) if lineage else "")
                    + pairs(0, "DICTIONARY", 5, "D", 330, nod_handle, 100, "AcDbDictionary", 281, 1)
                    if nod
                    else ""
                )
                + pairs(0, "DICTIONARY", 5, "60", 330, nod_handle, 100, "AcDbDictionary", 3, "OWN", 360, "61")
                + pairs(0, "XRECORD", 5, "61", 330, "60", 100, "AcDbXrecord", 1, "own")
                # The edit's lineage journal, owned by the named objects dictionary like the real one.
                + (pairs(0, "XRECORD", 5, lineage, 330, nod_handle, 100, "AcDbXrecord", 1, journal) if lineage else "")
                + pairs(0, "DICTIONARY", 5, notes, 330, "50", 100, "AcDbDictionary", 3, "NOTES", 360, record)
                + pairs(0, "XRECORD", 5, record, 330, notes, 100, "AcDbXrecord", 1, "notes")
                + pairs(0, "XRECORD", 5, spare, 330, nod_handle, 100, "AcDbXrecord", 1, "spare")
                + pairs(0, "SCALE", 5, other, 330, nod_handle, 100, "AcDbScale", 300, "1:1")
                + (pairs(0, "DICTIONARY", 5, circle_notes, 330, "100", 100, "AcDbDictionary") if circle_data else "")
                + pairs(0, "ENDSEC", 0, "EOF"),
                encoding="utf-8",
            )
            return path

        self.assertEqual(
            added_handles_from_receipt(
                {"changes": [{"op": "add", "handle_hex": "100"}, {"op": "add", "handle_hex": "101"}, {"op": "move", "handle_hex": "50"}]}
            ),
            {"100", "101"},
        )
        # A center mark is one add of several lines, each listed in `handles`.
        mark = {"changes": [{"op": "add", "handle_hex": "1a0", "handles": ["1a0", "1a1", "1a2"]}]}
        self.assertEqual(added_handles_from_receipt(mark), {"1A0", "1A1", "1A2"})
        self.assertEqual(added_handles_from_receipt({"entities_created": 2}), set())
        # An add that lists no handle contributes nothing rather than an empty or "NONE" handle.
        blank = {"changes": [{"op": "add", "handle_hex": None, "handles": ["", None]}]}
        self.assertEqual(added_handles_from_receipt(blank), set())
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            before = export(root / "before.dxf", 0x100)
            after = export(root / "after.dxf", 0x102, added=True)
            clean = oda_strict_compare_pair(before, after, {"100", "101"})
            self.assertTrue(clean["strict_clean"], clean)
            self.assertEqual((clean["shared_handles_checked"], clean["export_objects_left_in_place"]), (4, 0))
            # What the export writes for an added entity is no object of the before export.
            with_data = export(root / "with_data.dxf", 0x102, added=True, circle_data=True)
            self.assertTrue(oda_strict_compare_pair(before, with_data, {"100", "101"})["strict_clean"])
            # Without the added handles the moved objects of the export look retyped and repointed.
            blind = oda_strict_compare_pair(before, after, set())
            self.assertFalse(blind["strict_clean"])
            self.assertGreater(blind["untouched_retyped_or_layer_drift"] + blind["code_360_dict_drift"], 0)
            # A handle that is not hex bounds nothing: the audit compares as it would without added handles.
            junk = oda_strict_compare_pair(before, after, {"ZZ"})
            self.assertEqual((junk["strict_clean"], junk["export_objects_left_in_place"]), (False, 0), junk)
            # A handle the edit only modified is no added handle: it pulls the bound below untouched source
            # objects, which then read as the export's own left in place. A false failure, never a false pass.
            modified = oda_strict_compare_pair(before, after, {"50", "100", "101"})
            self.assertFalse(modified["strict_clean"], modified)
            self.assertGreater(modified["export_objects_left_in_place"], 0, modified)
            for change, field in (
                ({"layer": "A-WALL"}, "untouched_retyped_or_layer_drift"),
                ({"points_at": "60"}, "code_360_dict_drift"),
                ({"points_at": 1}, "code_360_dict_drift"),
                ({"points_at": 3}, "code_360_dict_drift"),
            ):
                with self.subTest(change=change):
                    moved = export(root / "moved.dxf", 0x102, added=True, **change)
                    other = oda_strict_compare_pair(before, moved, {"100", "101"})
                    self.assertEqual((other["strict_clean"], other[field]), (False, 1), other)

            # Two objects of the export with no dictionary keys still differ by what they hold.
            on_record = export(root / "on_record.dxf", 0x100, points_at=1)
            same = export(root / "same.dxf", 0x102, added=True, points_at=1)
            kept = oda_strict_compare_pair(on_record, same, {"100", "101"})
            self.assertTrue(kept["strict_clean"], kept)
            swapped = export(root / "swapped.dxf", 0x102, added=True, points_at=2)
            repointed = oda_strict_compare_pair(on_record, swapped, {"100", "101"})
            self.assertEqual((repointed["strict_clean"], repointed["code_360_dict_drift"]), (False, 1), repointed)

            # An object of the source DWG past the first added handle is no object of the export, and is
            # not left out on both sides unseen.
            stray_before = export(root / "stray_before.dxf", 0x100, stray=True)
            stray_after = export(root / "stray_after.dxf", 0x102, added=True, stray=True)
            stray = oda_strict_compare_pair(stray_before, stray_after, {"100", "101"})
            self.assertEqual((stray["strict_clean"], stray["export_objects_left_in_place"]), (False, 1), stray)
            # Nor is an object of the export that no longer holds the same.
            changed = export(root / "changed.dxf", 0x102, added=True)
            text = changed.read_text(encoding="utf-8")
            changed.write_text(text.replace("1\nspare\n", "1\nedited\n"), encoding="utf-8")
            edited = oda_strict_compare_pair(before, changed, {"100", "101"})
            self.assertEqual((edited["strict_clean"], edited["export_objects_left_in_place"]), (False, 1), edited)

            # The first edit of an AC1021+ DWG with no journal allocates its lineage XRECORD after the added
            # entities and outside the receipt's changes, so the export's objects start one handle later.
            # Without a named objects dictionary in the export nothing lists that XRECORD as the journal, so
            # it is unexpected rather than waved through under an assumed handle C (fail-closed, #1310).
            first_journal = export(root / "first_journal.dxf", 0x103, added=True, lineage="102", journal="j1")
            journaled = oda_strict_compare_pair(before, first_journal, {"100", "101"})
            self.assertEqual(
                (journaled["strict_clean"], journaled["unexpected_after_objects"], journaled["export_objects_left_in_place"]),
                (False, 1, 0),
                journaled,
            )
            # Without NOD identifying the journal key, an XRECORD rewritten in place is flagged as drift
            # instead of silently ignored; the `nod=True` case below proves real lineage updates pass.
            kept_journal = export(root / "kept_journal.dxf", 0x100, lineage="62", journal="j1")
            next_journal = export(root / "next_journal.dxf", 0x102, added=True, lineage="62", journal="j2")
            unlabeled = oda_strict_compare_pair(kept_journal, next_journal, {"100", "101"})
            self.assertEqual((unlabeled["strict_clean"], unlabeled["untouched_geometry_drift"]), (False, 1), unlabeled)
            # Skipping the journal does not hide an object of the source DWG that kept its handle, nor one of
            # the export that no longer holds the same.
            stray_journal = export(root / "stray_journal.dxf", 0x103, added=True, stray=True, lineage="102", journal="j1")
            missed = oda_strict_compare_pair(stray_before, stray_journal, {"100", "101"})
            self.assertEqual((missed["strict_clean"], missed["export_objects_left_in_place"]), (False, 1), missed)
            changed_journal = export(root / "changed_journal.dxf", 0x103, added=True, lineage="102", journal="j1")
            text = changed_journal.read_text(encoding="utf-8")
            changed_journal.write_text(text.replace("1\nspare\n", "1\nedited\n"), encoding="utf-8")
            drifted = oda_strict_compare_pair(before, changed_journal, {"100", "101"})
            self.assertEqual((drifted["strict_clean"], drifted["export_objects_left_in_place"]), (False, 1), drifted)

            # With the named objects dictionary in the exports: it keeps its handle, gains a 350 key for the
            # journal and lists the export's moved records, and the audit still checks it and stays clean.
            nod_before = export(root / "nod_before.dxf", 0x100, nod=True)
            nod_after = export(root / "nod_after.dxf", 0x103, added=True, nod=True, lineage="102", journal="j1")
            with_nod = oda_strict_compare_pair(nod_before, nod_after, {"100", "101"})
            self.assertTrue(with_nod["strict_clean"], with_nod)
            self.assertEqual((with_nod["shared_handles_checked"], with_nod["export_objects_left_in_place"]), (6, 0))
            self.assertEqual((with_nod["unexpected_after_objects"], with_nod["nod_lineage_key_lost"]), (0, 0))
            # A later edit rewrites the journal the dictionary already lists.
            nod_kept = export(root / "nod_kept.dxf", 0x100, nod=True, lineage="62", journal="j1")
            nod_next = export(root / "nod_next.dxf", 0x102, added=True, nod=True, lineage="62", journal="j2")
            self.assertTrue(oda_strict_compare_pair(nod_kept, nod_next, {"100", "101"})["strict_clean"])
            # The dictionary compares without its journal key on both sides, so a key the edit dropped is
            # reported on its own, even with the journal XRECORD itself left exactly as it was (#1310).
            nod_keyless = export(root / "nod_keyless.dxf", 0x102, added=True, nod=True, lineage="62", journal="j1")
            ktext = nod_keyless.read_text(encoding="utf-8")
            nod_keyless.write_text(ktext.replace(pairs(3, "MAIYULAO_LINEAGE_V1", 350, "62"), ""), encoding="utf-8")
            keyless = oda_strict_compare_pair(nod_kept, nod_keyless, {"100", "101"})
            self.assertEqual(
                (
                    keyless["strict_clean"],
                    keyless["nod_lineage_key_lost"],
                    keyless["lineage_entry_drift"],
                    keyless["untouched_geometry_drift"],
                    keyless["deleted_handles"],
                ),
                (False, 1, 1, 0, 0),
                keyless,
            )
            # Gaining the key is the edit's first journal, not a loss.
            self.assertEqual(oda_strict_compare_pair(nod_before, nod_after, {"100", "101"})["nod_lineage_key_lost"], 0)
            # The journal's key is no blind spot for the dictionary's hard pointers: one the edit added is reported.
            nod_hard = export(root / "nod_hard.dxf", 0x103, added=True, nod=True, lineage="102", journal="j1", lineage_code=360)
            hard = oda_strict_compare_pair(nod_before, nod_hard, {"100", "101"})
            self.assertEqual((hard["strict_clean"], hard["code_360_dict_drift"]), (False, 1), hard)

            # An unmatched UNKNOWN record inserted among moved export objects (A,UNKNOWN,B) fails (#1434/#1310).
            unknown = export(root / "unknown.dxf", 0x103, added=True)
            utext = unknown.read_text(encoding="utf-8").replace(
                "0\nENDSEC\n0\nEOF\n",
                pairs(0, "UNKNOWN", 5, "102", 330, "C", 1, "bad") + "0\nENDSEC\n0\nEOF\n",
            )
            unknown.write_text(utext, encoding="utf-8")
            bad_unknown = oda_strict_compare_pair(before, unknown, {"100", "101"})
            self.assertEqual((bad_unknown["strict_clean"], bad_unknown["unexpected_after_objects"]), (False, 1), bad_unknown)

            # With NOD present, an unreferenced XRECORD owned by C is also rejected as unexpected.
            stray_xrec = export(root / "stray_xrec.dxf", 0x103, added=True, nod=True)
            stext = stray_xrec.read_text(encoding="utf-8").replace(
                "0\nENDSEC\n0\nEOF\n",
                pairs(0, "XRECORD", 5, "102", 330, "C", 100, "AcDbXrecord", 1, "rogue") + "0\nENDSEC\n0\nEOF\n",
            )
            stray_xrec.write_text(stext, encoding="utf-8")
            bad_xrec = oda_strict_compare_pair(nod_before, stray_xrec, {"100", "101"})
            self.assertEqual((bad_xrec["strict_clean"], bad_xrec["unexpected_after_objects"]), (False, 1), bad_xrec)

            # Deleting a surviving pre-existing entity fails even when shared handles match (#1310).
            deleted = export(root / "deleted.dxf", 0x102, added=True)
            dtext = deleted.read_text(encoding="utf-8").replace(
                pairs(0, "XRECORD", 5, "61", 330, "60", 100, "AcDbXrecord", 1, "own"),
                "",
            )
            deleted.write_text(dtext, encoding="utf-8")
            bad_del = oda_strict_compare_pair(before, deleted, {"100", "101"})
            self.assertEqual((bad_del["strict_clean"], bad_del["deleted_handles"]), (False, 1), bad_del)

            # Geometry edit on a surviving pre-existing entity fails (#1310).
            geom = export(root / "geom.dxf", 0x102, added=True)
            gtext = geom.read_text(encoding="utf-8").replace(
                pairs(0, "LINE", 5, "50", 102, "{ACAD_XDICTIONARY"),
                pairs(0, "LINE", 5, "50", 10, "99.0", 102, "{ACAD_XDICTIONARY"),
            )
            geom.write_text(gtext, encoding="utf-8")
            bad_geom = oda_strict_compare_pair(before, geom, {"100", "101"})
            self.assertEqual((bad_geom["strict_clean"], bad_geom["untouched_geometry_drift"]), (False, 1), bad_geom)

            # The named objects dictionary is read from the export, not assumed to be handle C (#1310).
            nod_1a_before = export(root / "nod_1a_before.dxf", 0x100, nod=True, nod_handle="1A")
            nod_1a_after = export(root / "nod_1a_after.dxf", 0x103, added=True, nod=True, nod_handle="1A", lineage="102", journal="j1")
            moved_nod = oda_strict_compare_pair(nod_1a_before, nod_1a_after, {"100", "101"})
            self.assertTrue(moved_nod["strict_clean"], moved_nod)
            self.assertEqual((moved_nod["shared_handles_checked"], moved_nod["export_objects_left_in_place"]), (6, 0))
            nod_1a_kept = export(root / "nod_1a_kept.dxf", 0x100, nod=True, nod_handle="1A", lineage="62", journal="j1")
            nod_1a_next = export(root / "nod_1a_next.dxf", 0x102, added=True, nod=True, nod_handle="1A", lineage="62", journal="j2")
            self.assertTrue(oda_strict_compare_pair(nod_1a_kept, nod_1a_next, {"100", "101"})["strict_clean"])
            # An XRECORD the dictionary does not list is still unexpected under a dictionary that is not C,
            # and one owned by a dictionary C that is not the root is no journal either.
            for owner in ("1A", "C"):
                with self.subTest(owner=owner):
                    rogue = export(root / "nod_1a_rogue.dxf", 0x103, added=True, nod=True, nod_handle="1A")
                    rtext = rogue.read_text(encoding="utf-8").replace(
                        "0\nENDSEC\n0\nEOF\n",
                        pairs(0, "XRECORD", 5, "102", 330, owner, 100, "AcDbXrecord", 1, "rogue") + "0\nENDSEC\n0\nEOF\n",
                    )
                    rogue.write_text(rtext, encoding="utf-8")
                    bad_rogue = oda_strict_compare_pair(nod_1a_before, rogue, {"100", "101"})
                    self.assertEqual((bad_rogue["strict_clean"], bad_rogue["unexpected_after_objects"]), (False, 1), bad_rogue)

            # Bounded DXF read rejects oversized inputs by their size, before parsing (#1310).
            from four_dim_metrics import _snapshot_dxf_tags

            with self.assertRaisesRegex(OdaDxfAuditError, "exceeds"):
                _snapshot_dxf_tags(before, None, max_bytes=16)
            # An export without a root dictionary has no named objects dictionary: no handle is assumed.
            self.assertIsNone(_snapshot_dxf_tags(before, None, max_bytes=before.stat().st_size)["nod_handle"])
            self.assertEqual(_snapshot_dxf_tags(nod_before, None, max_bytes=None)["nod_handle"], "C")
            # Only the named objects dictionary keeps a second signature; every other object reuses the raw one.
            snap = _snapshot_dxf_tags(nod_after, 0x100)
            self.assertTrue(all(row["content"] is snap["contents"][h] for h, row in snap["handles"].items() if h != "C"))
            self.assertNotEqual(snap["handles"]["C"]["content"], snap["contents"]["C"])
            # The size limit is configurable per run: a byte count, 0 for none; a bad value fails the audit.
            biggest = max(before.stat().st_size, after.stat().st_size)
            for value, ok in (("", True), ("0", True), (str(biggest), True), (str(biggest - 1), False), ("-1", False), ("256MB", False)):
                with self.subTest(limit=value), patch.dict(os.environ, {"MAIYULAO_ODA_DXF_MAX_BYTES": value}):
                    if ok:
                        self.assertTrue(oda_strict_compare_pair(before, after, {"100", "101"})["strict_clean"])
                    else:
                        with self.assertRaises(OdaDxfAuditError):
                            oda_strict_compare_pair(before, after, {"100", "101"})

            # Codex r1 counterexamples: forged ACAD_XREC_ROUNDTRIP dict owning UNKNOWN, duplicate
            # MAIYULAO_LINEAGE_V1 entries, and soft-pointer redirection to an identical XRECORD must fail.
            forged = export(root / "forged_rt.dxf", 0x104, added=True, nod=True)
            ftext = forged.read_text(encoding="utf-8").replace(
                "0\nENDSEC\n0\nEOF\n",
                pairs(0, "DICTIONARY", 5, "102", 330, "C", 100, "AcDbDictionary", 281, 1, 3, "ACAD_XREC_ROUNDTRIP")
                + pairs(0, "UNKNOWN", 5, "103", 330, "102", 1, "rogue")
                + "0\nENDSEC\n0\nEOF\n",
            )
            forged.write_text(ftext, encoding="utf-8")
            bad_rt = oda_strict_compare_pair(nod_before, forged, {"100", "101"})
            self.assertEqual((bad_rt["strict_clean"], bad_rt["unexpected_after_objects"]), (False, 2), bad_rt)

            dup_before = export(root / "dup_before.dxf", 0x100, nod=True, lineage="62", journal="same")
            dup_after = export(root / "dup_after.dxf", 0x102, added=True, nod=True, lineage="62", journal="same")
            extra_rec = pairs(0, "XRECORD", 5, "63", 330, "C", 100, "AcDbXrecord", 1, "same")
            dup_before.write_text(dup_before.read_text(encoding="utf-8").replace("0\nENDSEC\n0\nEOF\n", extra_rec + "0\nENDSEC\n0\nEOF\n"), encoding="utf-8")
            dup_after.write_text(
                dup_after.read_text(encoding="utf-8")
                .replace(
                    pairs(3, "MAIYULAO_LINEAGE_V1", 350, "62"),
                    pairs(3, "MAIYULAO_LINEAGE_V1", 350, "62", 3, "MAIYULAO_LINEAGE_V1", 350, "63"),
                )
                .replace("0\nENDSEC\n0\nEOF\n", extra_rec + "0\nENDSEC\n0\nEOF\n"),
                encoding="utf-8",
            )
            bad_dup = oda_strict_compare_pair(dup_before, dup_after, {"100", "101"})
            self.assertEqual((bad_dup["strict_clean"], bad_dup["lineage_entry_drift"]), (False, 1), bad_dup)

            redir_after = export(root / "redir_after.dxf", 0x102, added=True, nod=True, lineage="62", journal="same")
            redir_after.write_text(
                redir_after.read_text(encoding="utf-8")
                .replace(pairs(3, "MAIYULAO_LINEAGE_V1", 350, "62"), pairs(3, "MAIYULAO_LINEAGE_V1", 350, "63"))
                .replace("0\nENDSEC\n0\nEOF\n", extra_rec + "0\nENDSEC\n0\nEOF\n"),
                encoding="utf-8",
            )
            bad_redir = oda_strict_compare_pair(dup_before, redir_after, {"100", "101"})
            self.assertEqual((bad_redir["strict_clean"], bad_redir["lineage_entry_drift"]), (False, 1), bad_redir)
            # A cut-short, malformed or missing export is an audit error the suites can record, not a crash.
            cut = root / "cut.dxf"
            cut.write_text(before.read_text(encoding="utf-8").replace("0\nEOF\n", ""), encoding="utf-8")
            malformed = root / "malformed.dxf"
            malformed.write_text("0\nSECTION\nxx\nHEADER\n", encoding="utf-8")
            for bad in (cut, malformed, root / "missing.dxf"):
                with self.subTest(bad=bad.name), self.assertRaises(OdaDxfAuditError):
                    oda_strict_compare_pair(bad, after, {"100", "101"})
            # Nor does the dictionary hide a record of the source DWG that kept its handle past the added ones.
            nod_stray_before = export(root / "nod_stray_before.dxf", 0x100, nod=True, stray=True)
            nod_stray = export(root / "nod_stray.dxf", 0x103, added=True, nod=True, stray=True, lineage="102", journal="j1")
            missed_nod = oda_strict_compare_pair(nod_stray_before, nod_stray, {"100", "101"})
            self.assertEqual((missed_nod["strict_clean"], missed_nod["export_objects_left_in_place"]), (False, 1), missed_nod)

    def test_oda_comparison_bounds_export_objects_by_the_source_handle_seed_1310(self) -> None:
        """Handles the edit allocated before its first add sit below it; the export starts at the seed (#1310)."""
        def pairs(*tags: object) -> str:
            return "".join(f"{code}\n{value}\n" for code, value in zip(tags[::2], tags[1::2]))

        def export(
            path: Path,
            first: int,
            *,
            seed: str = "",
            prelude: tuple[str, ...] = (),
            added: bool = False,
            points_at: str = "",
            notes: str = "notes",
            line_x: str = "1.0",
            line_tags: tuple[object, ...] = (),
            rogue: str = "",
        ) -> Path:
            made, record = f"{first:X}", f"{first + 1:X}"
            header = pairs(0, "SECTION", 2, "HEADER", 9, "$ACADVER", 1, "AC1032", 9, "$HANDSEED", 5, seed, 0, "ENDSEC")
            # The edit's prelude makes table records, such as text styles, owned by their table.
            styles = "".join(
                pairs(0, "STYLE", 5, h, 330, "3", 100, "AcDbSymbolTableRecord", 2, f"STYLE_{h}") for h in prelude
            )
            line = pairs(0, "LINE", 5, "50", 102, "{ACAD_XDICTIONARY", 360, points_at or made, 102, "}")
            line += pairs(330, "1F", 100, "AcDbEntity", 8, "0", *(line_tags or (10, line_x, 20, "0.0")))
            if added:
                line += pairs(0, "CIRCLE", 5, "100", 330, "1F", 100, "AcDbEntity", 8, "0")
                line += pairs(0, "LINE", 5, "101", 330, "1F", 100, "AcDbEntity", 8, "0")
            path.write_text(
                (header if seed else "")
                + pairs(0, "SECTION", 2, "TABLES", 0, "LAYER", 5, "10", 2, "0")
                + styles
                + pairs(0, "ENDSEC", 0, "SECTION", 2, "ENTITIES")
                + line
                + pairs(0, "ENDSEC", 0, "SECTION", 2, "OBJECTS")
                + pairs(0, "DICTIONARY", 5, "60", 330, "0", 100, "AcDbDictionary", 3, "OWN", 360, "61")
                + pairs(0, "XRECORD", 5, "61", 330, "60", 100, "AcDbXrecord", 1, "own")
                + pairs(0, "DICTIONARY", 5, made, 330, "50", 100, "AcDbDictionary", 3, "NOTES", 360, record)
                + pairs(0, "XRECORD", 5, record, 330, made, 100, "AcDbXrecord", 1, notes)
                + (pairs(0, "XRECORD", 5, rogue, 330, "60", 100, "AcDbXrecord", 1, "rogue") if rogue else "")
                + pairs(0, "ENDSEC", 0, "EOF"),
                encoding="utf-8",
            )
            return path

        added = {"100", "101"}
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            # The source seed is FE: the export numbers its own objects FE and FF. The edit allocates two
            # styles at FE and FF before its adds at 100 and 101, and the after export starts at 102.
            before = export(root / "before.dxf", 0xFE, seed="FE")
            after = export(root / "after.dxf", 0x102, seed="102", prelude=("FE", "FF"), added=True)
            clean = oda_strict_compare_pair(before, after, added)
            self.assertTrue(clean["strict_clean"], clean)
            self.assertEqual(
                (clean["source_handle_bound"], clean["edit_prelude_objects"], clean["deleted_handles"]),
                ("FE", 2, 0),
                clean,
            )
            self.assertEqual((clean["code_360_dict_drift"], clean["unexpected_after_objects"]), (0, 0), clean)
            self.assertEqual(clean["untouched_geometry_drift_details"], [])
            # Bounded by the first added handle alone, the same pair shows the false report of #1310.
            seedless = export(root / "seedless.dxf", 0xFE)
            blind = oda_strict_compare_pair(seedless, after, added)
            self.assertFalse(blind["strict_clean"], blind)
            self.assertEqual(blind["source_handle_bound"], "100")
            self.assertGreater(blind["deleted_handles"] + blind["code_360_dict_drift"], 0, blind)
            # A seed at or above the first added handle leaves the bound at it.
            high = oda_strict_compare_pair(export(root / "high.dxf", 0xFE, seed="200"), after, added)
            self.assertEqual((high["source_handle_bound"], high["edit_prelude_objects"]), ("100", 0), high)

            # The prelude window hides no real change: an export object that changed, an untouched
            # entity repointed at a prelude object, or a stray object of no known provenance.
            changed = export(root / "changed.dxf", 0x102, seed="102", prelude=("FE", "FF"), added=True, notes="other")
            moved = oda_strict_compare_pair(before, changed, added)
            self.assertFalse(moved["strict_clean"], moved)
            self.assertGreater(moved["export_objects_left_in_place"] + moved["code_360_dict_drift"], 0, moved)
            repointed = export(root / "repointed.dxf", 0x102, seed="102", prelude=("FE", "FF"), added=True, points_at="FE")
            bad_ref = oda_strict_compare_pair(before, repointed, added)
            self.assertEqual((bad_ref["strict_clean"], bad_ref["code_360_dict_drift"]), (False, 1), bad_ref)
            stray = export(root / "stray.dxf", 0x102, seed="102", prelude=("FE", "FF"), added=True, rogue="110")
            bad_stray = oda_strict_compare_pair(before, stray, added)
            self.assertEqual((bad_stray["strict_clean"], bad_stray["unexpected_after_objects"]), (False, 1), bad_stray)
            # A seed below a source object keeps that object in place past it: a false failure, never a pass.
            low = oda_strict_compare_pair(export(root / "low.dxf", 0xFE, seed="50"), after, added)
            self.assertFalse(low["strict_clean"], low)
            self.assertGreater(low["export_objects_left_in_place"], 0, low)

            # Drift on an untouched handle is listed with the tags each side alone holds.
            shifted = export(root / "shifted.dxf", 0x102, seed="102", prelude=("FE", "FF"), added=True, line_x="2.0")
            drift = oda_strict_compare_pair(before, shifted, added)
            self.assertEqual((drift["strict_clean"], drift["untouched_geometry_drift"]), (False, 1), drift)
            self.assertEqual(
                drift["untouched_geometry_drift_details"],
                [{"handle": "50", "type": "LINE", "before_only": [[10, "1.0"]], "after_only": [[10, "2.0"]], "reordered": False}],
            )
            # The same tags in another order still drift, and say so.
            swapped = export(
                root / "swapped.dxf", 0x102, seed="102", prelude=("FE", "FF"), added=True, line_tags=(20, "0.0", 10, "1.0")
            )
            order = oda_strict_compare_pair(before, swapped, added)
            self.assertEqual(order["untouched_geometry_drift"], 1, order)
            self.assertEqual(order["untouched_geometry_drift_details"][0]["reordered"], True, order)

            # Duplicate DXF handles (including leading-zero variants) must fail closed instead of
            # letting a trailing original record overwrite a drifted one (#1310).
            for dup_name, dup_handle in (("exact", "50"), ("padded", "0050")):
                dup_after = export(root / f"dup_{dup_name}.dxf", 0x102, seed="102", prelude=("FE", "FF"), added=True)
                orig = dup_after.read_text(encoding="utf-8")
                drifted_line = pairs(
                    0, "LINE", 5, "50", 102, "{ACAD_XDICTIONARY", 360, "102", 102, "}",
                    330, "1F", 100, "AcDbEntity", 8, "0", 10, "9.0", 20, "0.0",
                )
                orig_line = pairs(
                    0, "LINE", 5, dup_handle, 102, "{ACAD_XDICTIONARY", 360, "102", 102, "}",
                    330, "1F", 100, "AcDbEntity", 8, "0", 10, "1.0", 20, "0.0",
                )
                marker = pairs(
                    0, "LINE", 5, "50", 102, "{ACAD_XDICTIONARY", 360, "102", 102, "}",
                    330, "1F", 100, "AcDbEntity", 8, "0", 10, "1.0", 20, "0.0",
                )
                self.assertIn(marker, orig)
                dup_after.write_text(orig.replace(marker, drifted_line + orig_line, 1), encoding="utf-8")
                with self.assertRaises(OdaDxfAuditError):
                    oda_strict_compare_pair(before, dup_after, added)
                with self.assertRaises(OdaDxfAuditError):
                    oda_strict_compare_pair(dup_after, after, added)

    def test_strict_edit_hands_the_receipts_added_handles_to_the_oda_audit_1306(self) -> None:
        """The corpus strict edit asks for its changes and audits with the two handles they list (#1306)."""
        receipts = {
            "both": {"changes": [{"op": "add", "handle_hex": "a8071", "id": "c"}, {"op": "add", "handle_hex": "a8072", "id": "l"}]},
            # Without `include_changes` the receipt lists no change, which once left the audit blind.
            "none": {"entities_created": 2},
            "one": {"changes": [{"op": "add", "handle_hex": "a8071"}]},
        }
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            items = []
            for name in receipts:
                src = root / f"{name}.dwg"
                src.write_bytes(b"AC1032" + b"\0" * 32)
                items.append(CorpusItem(src, f"{name}.dwg", ".dwg", "AC1032", "tier1_core", 1))
            codes: list[str] = []

            def runner(args: list[str]) -> tuple[int, dict, str]:
                code, sub = args[args.index("--code") + 1], Path(args[args.index("--workspace") + 1])
                codes.append(code)
                (sub / "edited.dwg").write_bytes(b"AC1032" + b"\1" * 32)
                name = list(receipts)[int(sub.name.removeprefix("c_"))]
                return 0, {"result": receipts[name]}, ""

            audit = Mock(return_value={"strict_clean": True})
            convert = Mock(side_effect=lambda _bin, dwgs, timeout: {k: v.with_suffix(".dxf") for k, v in dwgs.items()})
            tally = Tally()
            with patch("four_dim_draw_suite.oda_batch_convert_to_dxf", convert), patch("four_dim_draw_suite.oda_strict_compare_pair", audit):
                _eval_corpus_strict_edits(runner, items, "ODAFileConverter", lambda _p: None, root / "work", tally)

        self.assertTrue(codes and all("include_changes: true" in c for c in codes))
        # The expected count is the number of adds the script makes, so the two cannot drift apart.
        self.assertEqual(len(_STRICT_EDIT_ADDS), 2)
        self.assertTrue(all(op in c for c in codes for op in _STRICT_EDIT_ADDS))
        self.assertTrue(all(c.count("tx.") - c.count("tx.commit") == len(_STRICT_EDIT_ADDS) for c in codes))
        self.assertEqual(audit.call_count, 1)
        self.assertEqual(audit.call_args.args[2], {"A8071", "A8072"})
        by_id = {r["id"]: r for r in tally.records}
        self.assertEqual(by_id["strict_edit::both.dwg"]["status"], "strict_pass")
        self.assertEqual(
            (by_id["strict_edit::none.dwg"]["status"], by_id["strict_edit::none.dwg"]["reason"]), ("fail", "receipt lists 0 of 2 added handles")
        )
        self.assertEqual(
            (by_id["strict_edit::one.dwg"]["status"], by_id["strict_edit::one.dwg"]["reason"]), ("fail", "receipt lists 1 of 2 added handles")
        )

    def test_strict_edit_records_an_unreadable_oda_export_as_a_failed_audit_1310(self) -> None:
        """An export the tag auditor refuses (too large, cut short) fails that drawing, not the suite (#1310)."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            items = []
            for name in ("big", "ok"):
                src = root / f"{name}.dwg"
                src.write_bytes(b"AC1032" + b"\0" * 32)
                items.append(CorpusItem(src, f"{name}.dwg", ".dwg", "AC1032", "tier1_core", 1))

            def runner(args: list[str]) -> tuple[int, dict, str]:
                sub = Path(args[args.index("--workspace") + 1])
                (sub / "edited.dwg").write_bytes(b"AC1032" + b"\1" * 32)
                return 0, {"result": {"changes": [{"op": "add", "handle_hex": "a8071"}, {"op": "add", "handle_hex": "a8072"}]}}, ""

            def audit(before: Path, _after: Path, _added: set[str]) -> dict:
                if before.name == "b_0.dxf":
                    raise OdaDxfAuditError(f"ODA DXF export exceeds 16 bytes: {before}")
                return {"strict_clean": True}

            convert = Mock(side_effect=lambda _bin, dwgs, timeout: {k: root / f"{k}.dxf" for k in dwgs})
            tally = Tally()
            with patch("four_dim_draw_suite.oda_batch_convert_to_dxf", convert), patch("four_dim_draw_suite.oda_strict_compare_pair", audit):
                _eval_corpus_strict_edits(runner, items, "ODAFileConverter", lambda _p: None, root / "work", tally)

        by_id = {r["id"]: r for r in tally.records}
        self.assertEqual(by_id["strict_edit::big.dwg"]["status"], "fail")
        self.assertTrue(by_id["strict_edit::big.dwg"]["reason"].startswith("ODA tag audit: ODA DXF export exceeds"))
        self.assertEqual(by_id["strict_edit::ok.dwg"]["status"], "strict_pass")

    def test_bricscad_bidir_audits_with_one_handle_per_step3_add_1310(self) -> None:
        """The BricsCAD round trip derives its expected added handles and points from its step-3 adds (#1310)."""
        receipts = {
            "one": {"changes": [{"op": "add", "handle_hex": "a1"}]},
            "two": {"changes": [{"op": "add", "handle_hex": "a1"}, {"op": "add", "handle_hex": "a2"}]},
            "none": {"entities_created": 1},
        }
        self.assertEqual(len(_BIDIR_STEP3_ADDS), 1)
        for name, receipt in receipts.items():
            with self.subTest(receipt=name), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                fixture = root / "repo" / "tests" / "fixtures" / "public_dwgs" / "title-block.dwg"
                fixture.parent.mkdir(parents=True)
                fixture.write_bytes(b"AC1032" + b"\0" * 32)
                apt = root / "apt.dwg"
                apt.write_bytes(b"AC1032" + b"\0" * 32)
                step3_codes: list[str] = []

                def runner(args: list[str], receipt: dict = receipt, step3_codes: list[str] = step3_codes) -> tuple[int, dict, str]:
                    code, ws = args[args.index("--code") + 1], Path(args[args.index("--workspace") + 1])
                    if "orig.dwg" in code:
                        (ws / "r1_ours.dwg").write_bytes(b"AC1032" + b"\1" * 32)
                        return 0, {"result": {"p0": 4, "p1": 5}}, ""
                    if 'cad.open("r2_bc.dwg"' in code:
                        step3_codes.append(code)
                        (ws / "r3_ours.dwg").write_bytes(b"AC1032" + b"\3" * 32)
                        return 0, {"result": {"p2": 5 + 1, "p3": 4 + 2 + len(_BIDIR_STEP3_ADDS), "receipt": receipt}}, ""
                    return 0, {"result": {}}, ""

                def bricscad(lines: list[str], _cwd: Path) -> tuple[int, str]:
                    for line in lines:
                        if "_.SAVEAS" in line:
                            Path(line.rsplit(" ", 1)[1].strip('")')).write_bytes(b"AC1032" + b"\2" * 32)
                    return 0, ""

                audit = Mock(return_value={"strict_clean": True})
                convert = Mock(side_effect=lambda _bin, dwgs, timeout: {k: v.with_suffix(".dxf") for k, v in dwgs.items()})
                tally = Tally()
                with patch("four_dim_draw_suite.oda_batch_convert_to_dxf", convert), patch("four_dim_draw_suite.oda_strict_compare_pair", audit):
                    _eval_bricscad_reactor_and_pingpong(
                        runner, bricscad, "ODAFileConverter", root / "repo", apt, root / "none.dwg", root / "work", tally
                    )
                row = {r["id"]: r for r in tally.records}["draw::bricscad_tier1_bidir_AC1032"]
                self.assertTrue(step3_codes and all(op in c for c in step3_codes for op in _BIDIR_STEP3_ADDS))
                self.assertTrue(all("include_changes: true" in c for c in step3_codes))
                if name == "one":
                    self.assertEqual(row["status"], "strict_pass", row)
                    self.assertEqual(audit.call_args.args[2], {"A1"})
                else:
                    count = len(added_handles_from_receipt(receipt))
                    self.assertEqual((row["status"], row["oda_clean"]), ("fail", False), row)
                    self.assertEqual(row["oda_error"], f"receipt lists {count} of {len(_BIDIR_STEP3_ADDS)} added handles")
                    audit.assert_not_called()

    def test_sampler_excludes_libredwg_tokens_and_assigns_tiers(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "clean").mkdir()
            (root / "libredwg").mkdir()
            (root / "clean" / "a2018.dwg").write_bytes(b"AC1032" + b"\x00" * 64)
            (root / "clean" / "b2010.dwg").write_bytes(b"AC1024" + b"\x00" * 64)
            (root / "clean" / "c2000.dwg").write_bytes(b"AC1015" + b"\x00" * 64)
            (root / "libredwg" / "gpl.dwg").write_bytes(b"AC1032" + b"\x00" * 64)

            self.assertIsNone(classify_cad_file(root / "libredwg" / "gpl.dwg", root))
            items = discover_tiered_corpus([root], mode="full")
            tiers = {it.rel_id: it.tier for it in items}
            self.assertEqual(
                tiers,
                {
                    "clean/a2018.dwg": "tier1_core",
                    "clean/b2010.dwg": "tier2_compat",
                    "clean/c2000.dwg": "tier3_legacy_import",
                },
            )

    def test_pdf_roundtrip_parallel_runs_concurrently_and_preserves_order(self) -> None:
        import threading

        barrier = threading.Barrier(3, timeout=5.0)
        lock = threading.Lock()
        active = 0
        peak = 0

        def runner(args):
            nonlocal active, peak
            if args[0] == "inspect":
                with lock:
                    active += 1
                    peak = max(peak, active)
                try:
                    barrier.wait()
                finally:
                    with lock:
                        active -= 1
                return 0, {"inspect": {"probe": {"pdf_is_raster_only": False}}}, ""
            return 0, {}, ""

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            items = []
            for idx in range(3):
                p = root / f"doc_{idx}.pdf"
                p.write_bytes(b"%PDF-1.4\n")
                items.append(CorpusItem(p, f"doc_{idx}.pdf", ".pdf", "PDF", "tier1_core", 1))
            tally = Tally()
            rows = _eval_corpus_pdf_roundtrip_fidelity(runner, items, lambda _p: 0, root / "w", tally, jobs=3)
        self.assertEqual(rows, [])
        self.assertGreaterEqual(peak, 3)
        self.assertEqual([r["id"] for r in tally.records], [f"vector_pdf_triage::doc_{i}.pdf" for i in range(3)])

    def test_four_dim_gate_incremental_partial_report_and_pdf_job_budget(self) -> None:
        import json
        import threading
        from unittest.mock import patch

        import four_dim_gate as gate
        from ratchet_propose import propose_update

        seen_pdf_jobs: list[int] = []
        partial_snapshots: list[dict] = []
        orig_atomic = gate._write_json_atomic

        def spy_atomic(path: Path, payload: dict) -> None:
            partial_snapshots.append(json.loads(json.dumps(payload)))
            orig_atomic(path, payload)

        def fake_tally_res(dim_name: str) -> dict:
            t = Tally()
            t.record("strict_pass", f"{dim_name}::ok")
            return {"tally": t.to_dict()}

        dr_pdf_barrier = threading.Barrier(2, timeout=5.0)

        def fake_draw(**_kw):
            dr_pdf_barrier.wait()
            return fake_tally_res("draw")

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_bin = root / "maiyulao-cad"
            fake_bin.write_bytes(b"#!/bin/sh\n")
            fake_bin.chmod(0o755)
            corpus = root / "corpus"
            corpus.mkdir()
            (corpus / "a.dwg").write_bytes(b"AC1032" + b"\x00" * 64)
            out_json = root / "report.json"

            with (
                patch.object(gate, "_write_json_atomic", side_effect=spy_atomic),
                patch.object(gate, "run_draw_suite", side_effect=fake_draw),
                patch.object(gate, "run_render_suite", side_effect=lambda **_kw: fake_tally_res("render")),
                patch.object(
                    gate,
                    "run_pdf_dwg_suite",
                    side_effect=lambda **kw: (seen_pdf_jobs.append(kw["jobs"]), dr_pdf_barrier.wait(), fake_tally_res("pdf-dwg"))[2],
                ),
                patch.object(gate, "run_takeoff_suite", side_effect=lambda **_kw: fake_tally_res("takeoff")),
                patch.object(gate, "run_perf_suite", side_effect=lambda **_kw: fake_tally_res("perf")),
            ):
                rc = gate.main([
                    "--bin", str(fake_bin), "--mode", "full", "--jobs", "4",
                    "--corpus-dir", str(corpus), "--out", str(out_json),
                ])

            self.assertEqual(rc, 0)
            self.assertEqual(seen_pdf_jobs, [3])  # 1 slot for draw+render + 3 for pdf-dwg = 4
            self.assertTrue(any(s.get("partial") is True and s.get("ok") is False for s in partial_snapshots))
            final_rep = json.loads(out_json.read_text(encoding="utf-8"))
            self.assertIs(final_rep.get("partial"), False)
            self.assertTrue(final_rep.get("ok"))
            # Per-dimension wall time (main #1250) survives the concurrent scheduler: every
            # executed dimension carries a non-negative elapsed_s in partial and final reports.
            self.assertEqual(sorted(final_rep["dimensions"]), sorted(gate.ALL_DIMS))
            for dim_name, dim_res in final_rep["dimensions"].items():
                self.assertIsInstance(dim_res.get("elapsed_s"), (int, float), dim_name)
                self.assertGreaterEqual(dim_res["elapsed_s"], 0.0, dim_name)
            for snap in partial_snapshots:
                if snap.get("partial") is True:
                    self.assertEqual(sorted(snap["dimensions"]), sorted(snap["completed_dims"]))
                    for dim_name in snap["completed_dims"]:
                        self.assertIn("elapsed_s", snap["dimensions"][dim_name], dim_name)

            # Solo pdf-dwg uses the full --jobs budget.
            seen_pdf_jobs.clear()
            with patch.object(
                gate,
                "run_pdf_dwg_suite",
                side_effect=lambda **kw: (seen_pdf_jobs.append(kw["jobs"]), fake_tally_res("pdf-dwg"))[1],
            ):
                rc2 = gate.main([
                    "--bin", str(fake_bin), "--mode", "full", "--dims", "pdf-dwg", "--jobs", "4",
                    "--corpus-dir", str(corpus), "--out", str(out_json),
                ])
            self.assertEqual(rc2, 0)
            self.assertEqual(seen_pdf_jobs, [4])
            solo_rep = json.loads(out_json.read_text(encoding="utf-8"))
            # Dimensions that were not requested never appear (no stray elapsed_s stubs).
            self.assertEqual(list(solo_rep["dimensions"]), ["pdf-dwg"])
            self.assertGreaterEqual(solo_rep["dimensions"]["pdf-dwg"]["elapsed_s"], 0.0)

        # Ratchet proposer must refuse incomplete partial reports.
        partial_res = propose_update({"partial": True, "dimensions": {}}, {"ratchet_floors": {"draw": 1}})
        self.assertEqual(partial_res["status"], "partial")
        self.assertFalse(partial_res["changed"])


if __name__ == "__main__":
    unittest.main()
