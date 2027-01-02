"""Unit tests (with negative falsification cases) for the 4-state honest ledger, 8x8 grid parity & sampler."""
from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

from PIL import Image, ImageDraw

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "scripts" / "eval"))

from edit_fidelity_spike import ATTR_VALUE
import four_dim_draw_suite
from four_dim_draw_suite import _STRICT_EDIT_ADDS, _check_apartment_move, _check_block_attributes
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
            lineage_as: tuple[str, str, str] = ("XRECORD", "C", "MAIYULAO_LINEAGE_V1"),
            hole: int | None = None,
            drop_spare: bool = False,
            hard: bool = False,
            root_owner: bool = True,
            extra_root: str = "",
            record_xdict: str = "",
            extra_360: int | str | None = None,
        ) -> Path:
            # `hard` writes what an ODA export of an AC1032 drawing holds: the named objects dictionary
            # owns its entries hard and lists them with 360, and the record carries its reactors.
            # `root_owner=False` writes that dictionary without an owner; `extra_root` writes another
            # dictionary nothing owns ("other"), which also lists ACAD_GROUP when "ambiguous".
            # `record_xdict` hangs a dictionary of round-trip data under the record, as its extension
            # dictionary ("linked") or only owned by it ("loose"); `extra_360` has the untouched
            # dictionary 60 list one more object with 360.

            # `hole` leaves a handle among the export's own objects for the extra record: A, extra, B.
            made = [f"{first + i + (hole is not None and i >= hole):X}" for i in range(5)]
            if hole is not None:
                lineage = f"{first + hole:X}"
            notes, record, spare, other, circle_notes = made
            kind, owner, key = lineage_as
            target = points_at if isinstance(points_at, str) else made[points_at]
            code = 360 if hard else 350
            nod = pairs(0, "DICTIONARY", 5, "C") + (pairs(330, "0") if root_owner else "") + pairs(100, "AcDbDictionary")
            nod += (pairs(280, 1, 281, 1) if hard else "") + (pairs(3, "ACAD_GROUP", code, "D") if extra_root else "")
            nod += pairs(3, "OWN", code, "60") + (pairs(3, key, code, lineage) if lineage and key else "")
            if extra_root:
                nod += pairs(0, "DICTIONARY", 5, "D", 330, "C", 100, "AcDbDictionary")
                nod += pairs(0, "DICTIONARY", 5, "E", 330, "0", 100, "AcDbDictionary")
                nod += pairs(3, "ACAD_GROUP", 350, "D") if extra_root == "ambiguous" else ""
            link = "" if extra_360 is None else extra_360 if isinstance(extra_360, str) else made[extra_360]
            journal = ""
            if lineage:
                xd, data = f"{first + 20:X}", f"{first + 21:X}"
                journal = pairs(0, kind, 5, lineage)
                journal += pairs(102, "{ACAD_REACTORS", 330, owner, 102, "}") if hard else ""
                journal += pairs(102, "{ACAD_XDICTIONARY", 360, xd, 102, "}") if record_xdict == "linked" else ""
                journal += pairs(330, owner, 100, "AcDbXrecord") + (pairs(280, 1) if hard else "") + pairs(1, "journal")
                if record_xdict:
                    journal += pairs(0, "DICTIONARY", 5, xd, 330, lineage, 100, "AcDbDictionary")
                    journal += pairs(3, "ACAD_XREC_ROUNDTRIP", 360, data)
                    journal += pairs(0, "XRECORD", 5, data, 330, xd, 100, "AcDbXrecord", 1, "round trip")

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
                + nod
                + pairs(0, "DICTIONARY", 5, "60", 330, "C", 100, "AcDbDictionary", 3, "OWN", 360, "61")
                + (pairs(3, "LINK", 360, link) if link else "")
                + journal
                + pairs(0, "XRECORD", 5, "61", 330, "60", 100, "AcDbXrecord", 1, "own")
                + pairs(0, "DICTIONARY", 5, notes, 330, "50", 100, "AcDbDictionary", 3, "NOTES", 360, record)
                + pairs(0, "XRECORD", 5, record, 330, notes, 100, "AcDbXrecord", 1, "notes")
                + ("" if drop_spare else pairs(0, "XRECORD", 5, spare, 330, "C", 100, "AcDbXrecord", 1, "spare"))
                + pairs(0, "SCALE", 5, other, 330, "C", 100, "AcDbScale", 300, "1:1")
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
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            before = export(root / "before.dxf", 0x100)
            after = export(root / "after.dxf", 0x102, added=True)
            clean = oda_strict_compare_pair(before, after, {"100", "101"})
            self.assertTrue(clean["strict_clean"], clean)
            self.assertEqual(
                (clean["shared_handles_checked"], clean["export_objects_left_in_place"], clean["unexplained_new_objects"]),
                (5, 0, 0),
            )
            # What the export writes for an added entity is no object of the before export.
            with_data = export(root / "with_data.dxf", 0x102, added=True, circle_data=True)
            self.assertTrue(oda_strict_compare_pair(before, with_data, {"100", "101"})["strict_clean"])
            # Without the added handles the moved objects of the export look retyped and repointed.
            blind = oda_strict_compare_pair(before, after, set())
            self.assertFalse(blind["strict_clean"])
            self.assertGreater(blind["untouched_retyped_or_layer_drift"] + blind["code_360_dict_drift"], 0)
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

            # A first edit of an AC1021+ DWG also writes its lineage XRECORD into the named objects
            # dictionary, at the handle after the added entities, which no receipt change lists. The
            # export's objects move past it too, and it is no object of the before export.
            journal = export(root / "journal.dxf", 0x103, added=True, lineage="102")
            with_journal = oda_strict_compare_pair(before, journal, {"100", "101"})
            self.assertTrue(with_journal["strict_clean"], with_journal)
            self.assertEqual(
                (
                    with_journal["shared_handles_checked"],
                    with_journal["export_objects_left_in_place"],
                    with_journal["unexplained_new_objects"],
                ),
                (5, 0, 0),
            )
            # With it there the audit still sees a source object kept in place, an object of the export
            # that changed or went missing, and an untouched entity repointed or moved to another layer.
            for change, field in (
                ({"stray": True}, "export_objects_left_in_place"),
                ({"drop_spare": True}, "export_objects_left_in_place"),
                ({"layer": "A-WALL"}, "untouched_retyped_or_layer_drift"),
                ({"points_at": 3}, "code_360_dict_drift"),
            ):
                with self.subTest(journal=change):
                    base = stray_before if change.get("stray") else before
                    moved = export(root / "journal_moved.dxf", 0x103, added=True, lineage="102", **change)
                    other = oda_strict_compare_pair(base, moved, {"100", "101"})
                    self.assertEqual((other["strict_clean"], other[field]), (False, 1), other)
            text = journal.read_text(encoding="utf-8")
            journal.write_text(text.replace("1\nspare\n", "1\nedited\n"), encoding="utf-8")
            edited = oda_strict_compare_pair(before, journal, {"100", "101"})
            self.assertEqual((edited["strict_clean"], edited["export_objects_left_in_place"]), (False, 1), edited)

            # The record the edit wrote may sit between two moved objects of the export: A, record, B.
            for key in ("MAIYULAO_LINEAGE_V1", "MAIYULAO_NET_AREAS_V1", "MAIYULAO_PDF_PARENTS_V1"):
                with self.subTest(between=key):
                    wrote = export(root / "between.dxf", 0x102, added=True, hole=2, lineage_as=("XRECORD", "C", key))
                    ok = oda_strict_compare_pair(before, wrote, {"100", "101"})
                    self.assertTrue(ok["strict_clean"], ok)
                    self.assertEqual((ok["export_objects_left_in_place"], ok["unexplained_new_objects"]), (0, 0), ok)
            # Any other object there still matches A and B in order, but is none of what the edit writes:
            # a record the named objects dictionary does not list, one of another type, one another
            # dictionary owns, one under a key the drawing does not write, and one under a key the
            # before export already had, which an edit rewrites in place.
            had_lineage = export(root / "had_lineage.dxf", 0x100, lineage="40")
            for base, lineage_as in (
                (before, ("XRECORD", "C", "")),
                (before, ("ACDBPLACEHOLDER", "C", "MAIYULAO_LINEAGE_V1")),
                (before, ("XRECORD", "60", "MAIYULAO_LINEAGE_V1")),
                (before, ("XRECORD", "C", "SOMEONE_ELSE_V1")),
                (had_lineage, ("XRECORD", "C", "MAIYULAO_LINEAGE_V1")),
            ):
                with self.subTest(unknown=lineage_as, had=base is had_lineage):
                    unknown = export(root / "unknown.dxf", 0x102, added=True, hole=2, lineage_as=lineage_as)
                    other = oda_strict_compare_pair(base, unknown, {"100", "101"})
                    self.assertFalse(other["strict_clean"], other)
                    self.assertEqual((other["export_objects_left_in_place"], other["unexplained_new_objects"]), (0, 1), other)

            # What an ODA export of an AC1032 strict_edit sample holds (#1306): the named objects
            # dictionary lists the record with 360, which is no 360 drift of it, and may have no owner
            # written, stand beside another root dictionary, or the record may carry an extension
            # dictionary of round-trip data. The record is still the one the edit wrote, at the handle
            # after the added entities or between two moved objects of the export.
            for shape in (
                {},
                {"hole": 2},
                {"root_owner": False},
                {"extra_root": "other"},
                {"record_xdict": "linked"},
                {"hole": 2, "root_owner": False, "record_xdict": "linked"},
                {"extra_360": "102"},
                {"extra_360": "100"},
            ):
                with self.subTest(oda=shape):
                    roots = {k: v for k, v in shape.items() if k in {"root_owner", "extra_root"}}
                    base = export(root / "oda_before.dxf", 0x100, hard=True, **roots)
                    # Without a hole the record takes the handle after the added entities.
                    first, at = (0x102, {}) if "hole" in shape else (0x103, {"lineage": "102"})
                    wrote = export(root / "oda_after.dxf", first, added=True, hard=True, **at, **shape)
                    ok = oda_strict_compare_pair(base, wrote, {"100", "101"})
                    self.assertTrue(ok["strict_clean"], ok)
                    self.assertEqual(
                        (ok["code_360_dict_drift"], ok["export_objects_left_in_place"], ok["unexplained_new_objects"]),
                        (0, 0, 0),
                        ok,
                    )

            # The same export still shows a source object kept in place, an object of the export gone
            # missing, an untouched entity repointed, and an untouched dictionary newly listing with 360
            # an object the edit did not write.
            hard_before = export(root / "hard_before.dxf", 0x100, hard=True)
            hard_stray = export(root / "hard_stray.dxf", 0x100, hard=True, stray=True)
            for change, field in (
                ({"stray": True}, "export_objects_left_in_place"),
                ({"drop_spare": True}, "export_objects_left_in_place"),
                ({"points_at": 3}, "code_360_dict_drift"),
                ({"points_at": 2}, "code_360_dict_drift"),
                ({"extra_360": 3}, "code_360_dict_drift"),
                ({"extra_360": "50"}, "code_360_dict_drift"),
            ):
                with self.subTest(oda_negative=change):
                    base = hard_stray if change.get("stray") else hard_before
                    moved = export(root / "hard_moved.dxf", 0x103, added=True, hard=True, lineage="102", **change)
                    other = oda_strict_compare_pair(base, moved, {"100", "101"})
                    self.assertEqual((other["strict_clean"], other[field]), (False, 1), other)
            # Nor does the wider shape take what the edit never writes: a record another dictionary owns,
            # one under a key the drawing does not write or the before export had, one owning an object
            # that is not its extension dictionary, or a root that two dictionaries could be.
            hard_had = export(root / "hard_had.dxf", 0x100, hard=True, lineage="40")
            ambiguous_before = export(root / "ambiguous_before.dxf", 0x100, hard=True, extra_root="ambiguous")
            for base, extra in (
                (hard_before, {"lineage_as": ("XRECORD", "60", "MAIYULAO_LINEAGE_V1")}),
                (hard_before, {"lineage_as": ("XRECORD", "C", "SOMEONE_ELSE_V1")}),
                (hard_had, {}),
                (hard_before, {"record_xdict": "loose"}),
                (ambiguous_before, {"extra_root": "ambiguous"}),
            ):
                with self.subTest(oda_unknown=extra, had=base is hard_had):
                    unknown = export(root / "hard_unknown.dxf", 0x102, added=True, hard=True, hole=2, **extra)
                    other = oda_strict_compare_pair(base, unknown, {"100", "101"})
                    self.assertFalse(other["strict_clean"], other)
                    self.assertGreaterEqual(other["unexplained_new_objects"], 1, other)
                    self.assertEqual(other["export_objects_left_in_place"], 0, other)

    def test_oda_comparison_bounds_export_objects_by_the_handle_seed_1306(self) -> None:
        """An edit may allocate before its first add; the before export's `$HANDSEED` bounds the source."""
        def pairs(*tags: object) -> str:
            return "".join(f"{code}\n{value}\n" for code, value in zip(tags[::2], tags[1::2]))

        def export(path: Path, seed: str, objects: list[tuple[str, str]], extra: str = "", added: bool = False) -> Path:
            header = pairs(0, "SECTION", 2, "HEADER", 9, "$ACADVER", 1, "AC1032")
            header += (pairs(9, "$HANDSEED", 5, seed) if seed else "") + pairs(0, "ENDSEC")
            entities = pairs(0, "LINE", 5, "50", 330, "1F", 100, "AcDbEntity", 8, "0") + extra
            if added:
                entities += pairs(0, "CIRCLE", 5, "101", 330, "1F", 100, "AcDbEntity", 8, "0")
                entities += pairs(0, "LINE", 5, "102", 330, "1F", 100, "AcDbEntity", 8, "0")
            body = "".join(pairs(0, "XRECORD", 5, h, 330, "C", 100, "AcDbXrecord", 1, text) for h, text in objects)
            path.write_text(
                header
                + pairs(0, "SECTION", 2, "TABLES", 0, "LAYER", 5, "10", 2, "0", 0, "ENDSEC")
                + pairs(0, "SECTION", 2, "ENTITIES") + entities + pairs(0, "ENDSEC")
                + pairs(0, "SECTION", 2, "OBJECTS", 0, "DICTIONARY", 5, "C", 330, "0", 100, "AcDbDictionary")
                + body
                + pairs(0, "ENDSEC", 0, "EOF"),
                encoding="utf-8",
            )
            return path

        added = {"101", "102"}
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            # The edit took 100 before its adds (a text style, say); the export's objects move past all three.
            after = export(root / "after.dxf", "105", [("100", "prelude"), ("103", "a"), ("104", "b")], added=True)
            before = export(root / "before.dxf", "100", [("100", "a"), ("101", "b")])
            ok = oda_strict_compare_pair(before, after, added)
            self.assertTrue(ok["strict_clean"], ok)
            self.assertEqual(
                (ok["source_handle_bound"], ok["edit_prelude_objects"], ok["export_objects_left_in_place"],
                 ok["unexplained_new_objects"]),
                ("100", 1, 0, 0),
                ok,
            )
            # Bounded by the first added handle alone, the prelude object reads as an unexplained one; so
            # it does when the seed is missing or not below the first added handle.
            for seed in ("", "200"):
                with self.subTest(seed=seed):
                    other = oda_strict_compare_pair(export(root / "b.dxf", seed, [("100", "a"), ("101", "b")]), after, added)
                    self.assertEqual((other["strict_clean"], other["source_handle_bound"]), (False, "101"), other)
            # A seed set below an object of the source DWG leaves it in place past the bound: a failure.
            stray = pairs(0, "POINT", 5, "F5", 330, "1F", 100, "AcDbEntity", 8, "0")
            low_before = export(root / "low_before.dxf", "F0", [("100", "a"), ("101", "b")], extra=stray)
            low_after = export(root / "low_after.dxf", "105", [("100", "prelude"), ("103", "a"), ("104", "b")],
                               extra=stray, added=True)
            low = oda_strict_compare_pair(low_before, low_after, added)
            self.assertEqual((low["strict_clean"], low["export_objects_left_in_place"]), (False, 1), low)
            # An object past the first added handle the edit does not account for is still unexplained.
            extra_after = export(root / "extra.dxf", "106", [("100", "prelude"), ("103", "a"), ("104", "?"), ("105", "b")],
                                 added=True)
            extra = oda_strict_compare_pair(before, extra_after, added)
            self.assertEqual((extra["strict_clean"], extra["unexplained_new_objects"]), (False, 1), extra)

            # An export holding one handle twice would let one object hide the other's drift: refused, as is
            # a truncated or unreadable one. Each is a `ValueError`, as before.
            for name, objects in (("dup", [("103", "a"), ("103", "b")]), ("padded", [("103", "a"), ("0103", "b")])):
                with self.subTest(duplicate=name):
                    dup = export(root / f"{name}.dxf", "105", [("100", "prelude"), *objects], added=True)
                    with self.assertRaisesRegex(OdaDxfAuditError, "Duplicate DXF handle"):
                        oda_strict_compare_pair(before, dup, added)
            truncated = root / "truncated.dxf"
            truncated.write_text(after.read_text(encoding="utf-8").rsplit("0\nENDSEC", 1)[0], encoding="utf-8")
            with self.assertRaisesRegex(OdaDxfAuditError, "Incomplete"):
                oda_strict_compare_pair(before, truncated, added)
            with self.assertRaises(ValueError):
                oda_strict_compare_pair(before, root / "missing.dxf", added)

    def test_strict_edit_suite_records_a_broken_oda_export_as_that_samples_failure(self) -> None:
        """One unreadable ODA export fails its sample; the suite goes on to the next one."""
        receipt = {"changes": [{"op": "add", "handle_hex": f"{0x101 + i:X}"} for i in range(len(_STRICT_EDIT_ADDS))]}
        scripts: list[str] = []

        def runner(args):
            scripts.append(args[-1])
            (Path(args[args.index("--workspace") + 1]) / "edited.dwg").write_bytes(b"AC1032" + b"\x00" * 64)
            return 0, {"result": receipt}, ""

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            items = []
            for name in ("broken.dwg", "fine.dwg"):
                (root / name).write_bytes(b"AC1032" + b"\x00" * 64)
                items.append(CorpusItem(root / name, name, ".dwg", "AC1032", "tier1_core", 1))
            good = root / "good.dxf"
            good.write_text("0\nSECTION\n2\nTABLES\n0\nLAYER\n5\n10\n2\n0\n0\nENDSEC\n0\nEOF\n", encoding="utf-8")
            broken = root / "broken.dxf"
            broken.write_text("0\nSECTION\n2\nTABLES\n0\nLAYER\n5\n10\n2\n0\n", encoding="utf-8")

            def convert(_oda, dwg_map, timeout=0):
                return {k: broken if k == "a_0" else good for k in dwg_map}

            tally = Tally()
            with patch.object(four_dim_draw_suite, "oda_batch_convert_to_dxf", convert):
                four_dim_draw_suite._eval_corpus_strict_edits(runner, items, "oda", lambda _p: None, root / "w", tally)
        self.assertEqual([(r["id"], r["status"]) for r in tally.records],
                         [("strict_edit::broken.dwg", "fail"), ("strict_edit::fine.dwg", "strict_pass")])
        self.assertIn("ODA tag audit", tally.records[0]["reason"])
        self.assertTrue(all(add in scripts[0] for add in _STRICT_EDIT_ADDS))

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
