"""PDF structure recovery matrix (#920): positive and negative cases for every metric."""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "scripts" / "eval"))

from pdf_structure_recovery import (  # noqa: E402
    QUERY_PAGE_ROWS,
    STAGE_EXPORT,
    STAGE_SOURCE_QUERY,
    VARIANTS,
    compare_structure,
    evaluate_structure_recovery,
    is_constraint_layer,
    page_rows,
    structure_signature,
    summarize_structure_rows,
)


def ins(block, path, attribs=None, x=0.0, y=0.0):
    return {"block_name": block, "insert_handle_path": list(path), "attribs": attribs or {}, "x": x, "y": y}


def dim(kind, layer="DIM"):
    return {"layer": layer, "dimension": {"dimension_type": kind}}


VALVES = [ins("VALVE", ["A1"], {"TAG": "V-1"}), ins("VALVE", ["A2"], {"TAG": "V-2"})]


class SignatureTest(unittest.TestCase):
    def test_equal_counts_with_split_definitions_are_not_equivalent(self) -> None:
        # Issue #920: two references of one valve come back as two INSERTs of two blocks.
        src = structure_signature(VALVES, [])
        split = structure_signature([ins("B1", ["X"], {"TAG": "V-1"}), ins("B2", ["Y"], {"TAG": "V-2"})], [])
        self.assertEqual(src["placements"], split["placements"])
        verdict = compare_structure(src, split)
        self.assertFalse(verdict["equivalent"])
        self.assertEqual([m for m, ok in verdict["checks"].items() if not ok], ["sharing"])

    def test_renamed_shared_definition_is_equivalent(self) -> None:
        renamed = [ins("REC_0001", ["Z1"], {"TAG": "V-1"}), ins("REC_0001", ["Z2"], {"TAG": "V-2"})]
        self.assertTrue(compare_structure(structure_signature(VALVES, []), structure_signature(renamed, []))["equivalent"])

    def test_coordinates_at_extreme_scales_do_not_change_structure(self) -> None:
        base = structure_signature(VALVES, [dim("linear")])
        for scale in (1e-9, 1e-3, 1.0, 1e6, 1e12):
            moved = [{**r, "x": r["x"] * scale + scale, "y": -scale} for r in VALVES]
            with self.subTest(scale=scale):
                self.assertEqual(structure_signature(moved, [dim("linear")]), base)

    def test_nested_placements_must_survive(self) -> None:
        nested = [ins("ROOM", ["R1"]), ins("CHAIR", ["R1", "C1"]), ins("CHAIR", ["R1", "C2"]),
                  ins("ROOM", ["R2"]), ins("CHAIR", ["R2", "C1"]), ins("CHAIR", ["R2", "C2"])]
        src = structure_signature(nested, [])
        self.assertEqual((src["placements"], src["top_level"], src["max_depth"]), (6, 2, 2))
        self.assertEqual(src["sharing"], [4, 2])
        # Flattened: same placement count and sharing, but nothing nested any more.
        flat = [ins("ROOM", [f"R{i}"]) for i in range(2)] + [ins("CHAIR", [f"C{i}"]) for i in range(4)]
        verdict = compare_structure(src, structure_signature(flat, []))
        self.assertFalse(verdict["checks"]["instances"])
        self.assertTrue(verdict["checks"]["sharing"])
        deep = [ins("L", [str(i) for i in range(n)]) for n in range(1, 33)]
        self.assertEqual(structure_signature(deep, [])["max_depth"], 32)

    def test_minsert_cells_are_one_path_element(self) -> None:
        # The scene IR writes a MINSERT cell into the same path element ("F[1,2]"), so array cells
        # sit at their parent's depth instead of adding a level per row/column.
        cells = [ins("GRID", ["F[0,0]"]), ins("GRID", ["F[1,2]"]), ins("GRID", ["F[1023,1023]"])]
        nested = [ins("BAY", ["B"]), ins("GRID", ["B", "F[0,0]"]), ins("GRID", ["B", "F[1,2]"])]
        top = structure_signature(cells, [])
        self.assertEqual((top["placements"], top["top_level"], top["max_depth"]), (3, 3, 1))
        sig = structure_signature(nested, [])
        self.assertEqual((sig["placements"], sig["top_level"], sig["max_depth"]), (3, 1, 2))
        # Splitting a cell into its own element would be a real depth change and must not compare equal.
        exploded = [ins("BAY", ["B"]), ins("GRID", ["B", "F", "[0,0]"]), ins("GRID", ["B", "F", "[1,2]"])]
        self.assertFalse(compare_structure(sig, structure_signature(exploded, []))["checks"]["instances"])

    def test_attribute_multiset_keeps_multiplicity(self) -> None:
        twice = [ins("TAG", ["1"], {"ID": "D1"}), ins("TAG", ["2"], {"ID": "D1"})]
        once = [ins("TAG", ["1"], {"ID": "D1"}), ins("TAG", ["2"], {"ID": "D2"})]
        missing = [ins("TAG", ["1"]), ins("TAG", ["2"])]
        src = structure_signature(twice, [])
        self.assertEqual(src["attributes"], [["ID", "D1", 2]])
        self.assertFalse(compare_structure(src, structure_signature(once, []))["checks"]["attributes"])
        self.assertFalse(compare_structure(src, structure_signature(missing, []))["checks"]["attributes"])

    def test_dimension_types_and_constraints_are_separate(self) -> None:
        src = structure_signature([], [dim("linear"), dim("aligned"), dim("linear", "*ADSK_CONSTRAINTS")])
        self.assertEqual(src["dimension_types"], {"aligned": 1, "linear": 1})
        self.assertEqual(src["constraints"], {"linear": 1})
        # Constraint dropped (#920: 14 -> 0) while ordinary dimensions survive.
        dropped = compare_structure(src, structure_signature([], [dim("linear"), dim("aligned")]))
        self.assertEqual([m for m, ok in dropped["checks"].items() if not ok], ["constraints"])
        # A constraint that comes back as an ordinary dimension is not a kept constraint.
        demoted = compare_structure(src, structure_signature([], [dim("linear"), dim("aligned"), dim("linear")]))
        self.assertFalse(demoted["checks"]["constraints"])
        self.assertFalse(demoted["checks"]["dimension_types"])
        retyped = compare_structure(src, structure_signature([], [dim("linear"), dim("rotated"), dim("linear", "*ADSK_CONSTRAINTS")]))
        self.assertEqual([m for m, ok in retyped["checks"].items() if not ok], ["dimension_types"])

    def test_constraint_layer_predicate(self) -> None:
        # Same cases as `cad-scene-ir::explode` tests for `is_constraint_dimension_layer`.
        for layer in (
            "*ADSK_CONSTRAINTS",
            " *adsk_constraints_1",
            " *aDsK_Constraints_1 ",
            "*LayerNameForDynamicConstraint",
            "*layernamefordynamicconstraint2",
            "*ADSK_CONSTRAINTS2",
            "*LayerNameForDynamicConstraint_12",
            "*ADSK_CONSTRAINTS_0",
        ):
            with self.subTest(layer=layer):
                self.assertTrue(is_constraint_layer(layer))
        for layer in (
            "ADSK_CONSTRAINTS",
            "DIM*ADSK_CONSTRAINTS",
            "CONSTRAINTS",
            "*ADSK_CONSTRAINT",
            "_LayerNameForDynamicConstraint",
            "LayerNameForDynamicConstraint",
            # Only an empty, digit or `_digit` suffix is a numbered variant.
            "*ADSK_CONSTRAINTSX",
            "*ADSK_CONSTRAINTS_",
            "*ADSK_CONSTRAINTS_A",
            "*ADSK_CONSTRAINTS_1X",
            "*adsk_constraints__1",
            "*ADSK_CONSTRAINTS_-1",
            "*ADSK_CONSTRAINTS 1",
            "*ADSK_CONSTRAINTS_\u0661",
            "*ADSK_CONSTRAINTS\u00b2",
            "*LayerNameForDynamicConstraints",
            "*LayerNameForDynamicConstraint_",
            # ASCII-only case folding, like Rust's `to_ascii_lowercase`.
            "*ADS\u212a_CONSTRAINTS",
            "*",
            "*ADSK",
            " ",
            "",
            None,
        ):
            with self.subTest(layer=layer):
                self.assertFalse(is_constraint_layer(layer))

    def test_empty_drawing(self) -> None:
        sig = structure_signature([], [])
        self.assertEqual((sig["placements"], sig["max_depth"], sig["sharing"]), (0, 0, []))
        self.assertTrue(compare_structure(sig, sig)["equivalent"])


class PagingTest(unittest.TestCase):
    @staticmethod
    def pager(rows, *, scene_truncated=False, stall_at=None):
        calls = []

        def runner(args):
            off = int(args[args.index("--offset") + 1])
            lim = int(args[args.index("--limit") + 1])
            calls.append(off)
            part = rows[off:off + lim]
            nxt = off + len(part) if off + len(part) < len(rows) else None
            if stall_at is not None and off >= stall_at:
                nxt = off
            return 0, {"instances": part, "next_offset": nxt,
                       "truncated": nxt is not None or scene_truncated}, ""
        return runner, calls

    def test_reads_every_page_from_one_to_many(self) -> None:
        for n in (0, 1, QUERY_PAGE_ROWS, QUERY_PAGE_ROWS + 1, 25 * QUERY_PAGE_ROWS + 7):
            rows = [{"i": i} for i in range(n)]
            runner, calls = self.pager(rows)
            with self.subTest(n=n):
                got, complete, err = page_rows(runner, ["query"], "instances")
                self.assertEqual((len(got), complete, err), (n, True, None))
                self.assertEqual(len(calls), max(1, -(-n // QUERY_PAGE_ROWS)))

    def test_truncated_scene_or_stalled_cursor_is_incomplete(self) -> None:
        rows = [{"i": i} for i in range(3 * QUERY_PAGE_ROWS)]
        runner, _ = self.pager(rows[:10], scene_truncated=True)
        self.assertFalse(page_rows(runner, ["query"], "instances")[1])
        runner, calls = self.pager(rows, stall_at=QUERY_PAGE_ROWS)
        got, complete, err = page_rows(runner, ["query"], "instances")
        self.assertFalse(complete)
        self.assertIn("did not advance", err)
        self.assertEqual(len(calls), 2)

    def test_errors_and_missing_rows_are_reported(self) -> None:
        self.assertEqual(page_rows(lambda a: (2, {}, "boom"), ["q"], "instances"), ([], False, "boom"))
        got = page_rows(lambda a: (0, {"entities": []}, ""), ["q"], "instances")
        self.assertFalse(got[1])


class MatrixTest(unittest.TestCase):
    """End-to-end over a fake CLI: fixed layout/page, all four variants, identity availability."""

    def run_matrix(self, source_rows, outputs, *, js_fail=False, source_query=None, export=None, js_result=None):
        """`source_query`/`export` override the fake CLI's reply for that call: (rc, payload, err[, write])."""
        calls: list[list[str]] = []
        tmp = Path(tempfile.mkdtemp())
        source = tmp / "src.dwg"
        work = tmp / "work"

        def runner(args):
            calls.append(args)
            if args[0] == "query":
                path = Path(args[2])
                if path == source and source_query is not None:
                    return source_query(args)
                inserts, dims = source_rows if path == source else outputs[path.stem.removeprefix("struct_")]
                rows = inserts if "INSERT" in args else dims
                key = "instances" if "INSERT" in args else "entities"
                return 0, {key: rows, "next_offset": None, "truncated": False}, ""
            if args[0] == "render" and args[-3] == "-o" and args[-2].endswith(".pdf"):
                if export is not None:
                    rc, payload, err, write = export
                    if write:
                        Path(args[-2]).write_bytes(b"%PDF")
                    return rc, payload, err
                Path(args[-2]).write_bytes(b"%PDF")
                return 0, {}, ""
            if args[0] == "import-pdf":
                Path(args[args.index("-o") + 1]).write_bytes(b"dwg")
                return 0, {"mode": "recover", "page": 1, "page_count": 1,
                           "use_source_identity": True, "source_entities": 9}, ""
            raise AssertionError(args)

        def eval_fn(ws, code):
            plan = json.loads(code.split("const plan = ", 1)[1].split(";\n", 1)[0])
            if js_fail:
                return 1, {}, "eval crashed"
            if js_result is not None:
                return 0, js_result, ""
            out = {}
            for name, file, opts in plan:
                if name == "recover_identity_ignored" and "boom" in outputs:
                    out[name] = {"error": "PDF_PARSE"}
                    continue
                (ws / file).write_bytes(b"dwg")
                out[name] = {"mode": opts["mode"], "page": opts["page"], "page_count": 1,
                             "use_source_identity": opts.get("useSourceIdentity", False),
                             "source_entities": 9 if opts.get("useSourceIdentity") else 0}
            return 0, out, ""

        return evaluate_structure_recovery(runner, eval_fn, source, work), calls

    def test_matrix_separates_modes_on_a_fixed_page(self) -> None:
        src = (VALVES, [dim("linear"), dim("linear", "*ADSK_CONSTRAINTS")])
        split = ([ins("B1", ["X"], {"TAG": "V-1"}), ins("B2", ["Y"], {"TAG": "V-2"})], [dim("linear")])
        outputs = {"visual": ([], []), "recover_source_identity": src,
                   "recover_identity_ignored": split, "cli_default": src}
        row, calls = self.run_matrix(src, outputs)
        self.assertEqual((row["layout"], row["page"]), ("Model", 1))
        export = next(c for c in calls if c[0] == "render" and c[-2].endswith(".pdf"))
        self.assertEqual(export[export.index("--layout") + 1], "Model")
        cli = next(c for c in calls if c[0] == "import-pdf" and c[1].endswith(".pdf"))
        self.assertEqual(cli[cli.index("--layout") + 1], "Page 1")
        self.assertTrue(all(c[c.index("--layout") + 1] == "Model" for c in calls if c[0] == "query"))
        cells = row["variants"]
        self.assertEqual(list(cells), [v.name for v in VARIANTS])
        self.assertEqual({k: c["equivalent"] for k, c in cells.items()},
                         {"visual": False, "recover_source_identity": True,
                          "recover_identity_ignored": False, "cli_default": True})
        self.assertEqual({k: c["identity_available"] for k, c in cells.items()},
                         {"visual": False, "recover_source_identity": True,
                          "recover_identity_ignored": False, "cli_default": True})
        self.assertEqual(sorted(m for m, ok in cells["recover_identity_ignored"]["checks"].items() if not ok),
                         ["constraints", "sharing"])
        summary = summarize_structure_rows([row])
        self.assertEqual(summary["visual"]["mismatch"]["instances"], 1)
        self.assertEqual(summary["cli_default"]["equivalent"], 1)

    def test_one_failed_variant_never_hides_the_others(self) -> None:
        src = (VALVES, [])
        outputs = {"visual": src, "recover_source_identity": src, "cli_default": src, "boom": None}
        row, _ = self.run_matrix(src, outputs)
        self.assertEqual(row["variants"]["recover_identity_ignored"], {"error": "PDF_PARSE"})
        self.assertTrue(row["variants"]["cli_default"]["equivalent"])
        summary = summarize_structure_rows([row])
        self.assertEqual(summary["recover_identity_ignored"]["errors"], 1)
        self.assertEqual(summary["recover_identity_ignored"]["equivalent"], 0)

    def test_eval_failure_marks_every_js_variant(self) -> None:
        src = (VALVES, [])
        row, _ = self.run_matrix(src, {"cli_default": src}, js_fail=True)
        for name in ("visual", "recover_source_identity", "recover_identity_ignored"):
            self.assertIn("eval crashed", row["variants"][name]["error"])
        self.assertTrue(row["variants"]["cli_default"]["equivalent"])

    def assert_row_failed(self, row, stage, needle):
        self.assertEqual((row["stage"], row["layout"], row["page"]), (stage, "Model", 1))
        self.assertIn(needle, row["error"])
        self.assertEqual(list(row["variants"]), [v.name for v in VARIANTS])
        for name, cell in row["variants"].items():
            with self.subTest(variant=name):
                self.assertEqual((cell["stage"], cell["equivalent"]), (stage, False))
                self.assertIn(needle, cell["error"])
        for name, acc in summarize_structure_rows([row]).items():
            with self.subTest(summary=name):
                self.assertEqual({k: acc[k] for k in ("samples", "equivalent", "errors", "row_errors")},
                                 {"samples": 1, "equivalent": 0, "errors": 1, "row_errors": 1})

    def test_source_query_failure_is_counted_for_every_variant(self) -> None:
        # Non-zero exit on the first source page: nothing is exported or imported.
        row, calls = self.run_matrix((VALVES, []), {}, source_query=lambda a: (3, {}, "DWG_READ: bad header"))
        self.assert_row_failed(row, STAGE_SOURCE_QUERY, "DWG_READ: bad header")
        self.assertFalse(any(c[0] == "render" for c in calls))
        # Exit 0 with a missing array, and an error on a later page, fail the same way.
        row, _ = self.run_matrix((VALVES, []), {}, source_query=lambda a: (0, {"oops": []}, ""))
        self.assert_row_failed(row, STAGE_SOURCE_QUERY, "no `instances` array")
        many = [ins("V", [f"A{i}"]) for i in range(QUERY_PAGE_ROWS + 1)]

        def later_page(args):
            off = int(args[args.index("--offset") + 1])
            if off:
                return 124, {}, ""
            return 0, {"instances": many[:QUERY_PAGE_ROWS], "next_offset": QUERY_PAGE_ROWS, "truncated": True}, ""
        row, _ = self.run_matrix((VALVES, []), {}, source_query=later_page)
        self.assert_row_failed(row, STAGE_SOURCE_QUERY, "exit 124")

    def test_export_failure_is_counted_for_every_variant(self) -> None:
        src = (VALVES, [dim("linear")])
        for label, export, needle in (
            ("non-zero exit", (2, {}, "PDF_EXPORT: layout missing", False), "PDF_EXPORT: layout missing"),
            ("non-zero exit without stderr", (139, {}, "", False), "export exit 139"),
            ("non-zero exit despite a file", (1, {}, "partial write", True), "partial write"),
            ("exit 0 without a PDF", (0, {}, "", False), "without writing the PDF"),
        ):
            with self.subTest(case=label):
                row, calls = self.run_matrix(src, {}, export=export)
                self.assert_row_failed(row, STAGE_EXPORT, needle)
                # The source was measured, so its signature stays on the row for the report.
                self.assertEqual(row["source"]["placements"], 2)
                self.assertTrue(row["source_complete"])
                self.assertFalse(any(c[0] == "import-pdf" for c in calls))

    def test_non_object_import_results_are_errors_not_crashes(self) -> None:
        src = (VALVES, [])
        row, _ = self.run_matrix(src, {"cli_default": src},
                                 js_result={"visual": "ok", "recover_source_identity": [], "recover_identity_ignored": 7})
        self.assertIn("import returned str", row["variants"]["visual"]["error"])
        self.assertIn("no import result", row["variants"]["recover_source_identity"]["error"])
        self.assertIn("import returned int", row["variants"]["recover_identity_ignored"]["error"])
        self.assertTrue(row["variants"]["cli_default"]["equivalent"])
        self.assertEqual(summarize_structure_rows([row])["visual"]["errors"], 1)

    def test_source_without_blocks_or_dimensions_is_skipped(self) -> None:
        row, calls = self.run_matrix(([], []), {})
        self.assertIsNone(row)
        self.assertFalse(any(c[0] == "render" for c in calls))


class SummaryTest(unittest.TestCase):
    GOOD = {"variants": {v.name: {"equivalent": True, "identity_available": True,
                                  "checks": {m: True for m in ("instances", "sharing")}} for v in VARIANTS}}

    def test_row_error_without_cells_is_counted(self) -> None:
        # Rows written before row-level failures carried cells, or by any other producer.
        for bad in ({"error": "boom"}, {"error": "boom", "variants": {}}, {"error": "boom", "variants": None}):
            with self.subTest(row=bad):
                for acc in summarize_structure_rows([bad]).values():
                    self.assertEqual((acc["samples"], acc["errors"], acc["row_errors"], acc["equivalent"]), (1, 1, 1, 0))

    def test_malformed_row_without_error_is_never_dropped(self) -> None:
        acc = summarize_structure_rows([{"variants": {"visual": "x"}}])
        self.assertEqual((acc["visual"]["samples"], acc["visual"]["errors"], acc["visual"]["row_errors"]), (1, 1, 0))
        self.assertEqual(acc["cli_default"]["errors"], 1)

    def test_counts_hold_from_empty_to_large_corpora(self) -> None:
        empty = summarize_structure_rows([])
        self.assertTrue(all(a["samples"] == a["errors"] == a["row_errors"] == 0 for a in empty.values()))
        for failed in (1, 10_000):
            rows = [self.GOOD] + [{"error": "boom"}] * failed
            with self.subTest(failed=failed):
                for acc in summarize_structure_rows(rows).values():
                    self.assertEqual((acc["samples"], acc["equivalent"], acc["errors"], acc["row_errors"]),
                                     (failed + 1, 1, failed, failed))


if __name__ == "__main__":
    unittest.main()
