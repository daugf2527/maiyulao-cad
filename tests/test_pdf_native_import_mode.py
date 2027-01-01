"""#1367: `pdf_native_blocks_dims` records the import mode `importPdf` reported, never an assumed one."""
from __future__ import annotations

import ast
import json
import os
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "scripts" / "eval"))

from four_dim_gate import GateConfig, _make_cli_runner
from four_dim_metrics import CorpusItem, Tally, run_eval
from four_dim_takeoff_pdf_suite import (
    ROUNDTRIP_IMPORT_OPTIONS,
    _eval_corpus_pdf_roundtrip_fidelity,
    native_blocks_dims_row,
)

ORIG = {"INSERT": 6, "DIMENSION": 11, "LINE": 40}
RECOVER = {"mode": "recover", "use_source_identity": True, "source_entities": 1544}


def _cli() -> str | None:
    found = os.environ.get("MAIYULAO_CAD_BIN")
    if found and Path(found).is_file():
        return found
    target = REPO_ROOT / "rust/cadpeek_rs/target"
    for profile in ("ci", "debug", "release"):
        if (target / profile / "maiyulao-cad").is_file():
            return str(target / profile / "maiyulao-cad")
    return None


class TestNativeBlocksDimsRow(unittest.TestCase):
    def test_recover_loss_with_source_identity_is_a_recover_regression(self) -> None:
        status, d = native_blocks_dims_row(RECOVER, ORIG, {"INSERT": 6, "DIMENSION": 2})
        self.assertEqual(status, "diff")
        self.assertEqual(d["import_mode"], "recover")
        self.assertIs(d["use_source_identity"], True)
        self.assertEqual(d["source_entities"], 1544)
        self.assertEqual(d["dims_before_after"], [11, 2])
        self.assertTrue(d["recover_regression"])

    def test_one_lost_insert_alone_is_enough(self) -> None:
        status, d = native_blocks_dims_row(RECOVER, ORIG, {"INSERT": 5, "DIMENSION": 11})
        self.assertEqual((status, d["recover_regression"]), ("diff", True))

    def test_recover_that_keeps_every_object_passes(self) -> None:
        for back in ({"INSERT": 6, "DIMENSION": 11}, {"INSERT": 9, "DIMENSION": 30}):
            status, d = native_blocks_dims_row(RECOVER, ORIG, back)
            self.assertEqual((status, d["recover_regression"]), ("strict_pass", False))

    def test_visual_loss_is_the_picture_baseline_not_a_recover_regression(self) -> None:
        imp = {"mode": "visual", "use_source_identity": True, "source_entities": 1544}
        status, d = native_blocks_dims_row(imp, ORIG, {})
        self.assertEqual((status, d["import_mode"], d["recover_regression"]), ("diff", "visual", False))

    def test_recover_without_source_identity_marks_is_not_flagged(self) -> None:
        for imp in ({**RECOVER, "source_entities": 0}, {**RECOVER, "source_entities": None}):
            _, d = native_blocks_dims_row(imp, ORIG, {})
            self.assertFalse(d["recover_regression"])

    def test_missing_or_malformed_report_is_never_guessed(self) -> None:
        for imp in (None, [], "visual", {}, {"mode": 1, "source_entities": True, "use_source_identity": "yes"}):
            with self.subTest(imp=imp):
                status, d = native_blocks_dims_row(imp, ORIG, {})
                self.assertEqual(status, "diff")
                self.assertIsNone(d["import_mode"])
                self.assertIsNone(d["source_entities"])
                self.assertIsNone(d["use_source_identity"])
                self.assertFalse(d["recover_regression"])

    def test_absent_types_do_not_count_as_lost(self) -> None:
        status, d = native_blocks_dims_row(RECOVER, {"DIMENSION": 3}, {"DIMENSION": 3})
        self.assertEqual((status, d["inserts_before_after"]), ("strict_pass", [0, 0]))


class TestImportModeIsNeverHardcoded(unittest.TestCase):
    def test_no_eval_script_records_a_literal_import_mode(self) -> None:
        offenders = []
        for path in sorted((REPO_ROOT / "scripts" / "eval").glob("*.py")):
            for node in ast.walk(ast.parse(path.read_text(encoding="utf-8"))):
                if isinstance(node, ast.keyword) and node.arg == "import_mode" and isinstance(node.value, ast.Constant):
                    offenders.append(f"{path.name}:{node.value.lineno}")
                if isinstance(node, ast.Dict):
                    for k, v in zip(node.keys, node.values):
                        if isinstance(k, ast.Constant) and k.value == "import_mode" and isinstance(v, ast.Constant):
                            offenders.append(f"{path.name}:{v.lineno}")
        self.assertEqual(offenders, [])

    def test_roundtrip_keeps_the_default_import(self) -> None:
        self.assertNotIn("mode", ROUNDTRIP_IMPORT_OPTIONS)
        self.assertNotIn("useSourceIdentity", ROUNDTRIP_IMPORT_OPTIONS)


@unittest.skipUnless(_cli(), "maiyulao-cad CLI not built")
class TestRealRoundtripReportsTheImportMode(unittest.TestCase):
    SAMPLE = REPO_ROOT / "tests/fixtures/public_dwgs/sample_AC1018.dwg"

    def setUp(self) -> None:
        if not self.SAMPLE.is_file():
            self.skipTest("fixture missing")
        self.runner = _make_cli_runner(GateConfig(_cli(), "pr", 1, None, None, None, None))

    def test_default_roundtrip_row_is_labelled_recover(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            item = CorpusItem(self.SAMPLE, "sample_AC1018.dwg", ".dwg", "AC1018", "tier1_core", 1)
            tally = Tally()
            _eval_corpus_pdf_roundtrip_fidelity(self.runner, [item], lambda _p: None, Path(tmp) / "w", tally)
        rows = [r for r in tally.records if r["id"].startswith("pdf_native_blocks_dims::")]
        self.assertEqual(len(rows), 1, tally.records)
        row = rows[0]
        self.assertEqual(row["import_mode"], "recover")
        self.assertIs(row["use_source_identity"], True)
        self.assertGreater(row["source_entities"], 0)
        ins, dims = row["inserts_before_after"], row["dims_before_after"]
        self.assertEqual((ins[0], dims[0]), (6, 11))
        lost = ins[1] < ins[0] or dims[1] < dims[0]
        self.assertEqual(row["recover_regression"], lost)
        self.assertEqual(row["status"], "diff" if lost else "strict_pass")

    def test_explicit_visual_import_is_labelled_visual(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            rc, _, err = self.runner(["render", "--allow-external-xrefs", str(self.SAMPLE), "-o", str(work / "exp.pdf"), "--json"])
            self.assertEqual(rc, 0, err)
            opts = json.dumps({**ROUNDTRIP_IMPORT_OPTIONS, "mode": "visual"})
            rc, res, err = run_eval(self.runner, work, f'return cad.importPdf("exp.pdf", "v.dwg", {opts});')
            self.assertEqual(rc, 0, err)
            _, ins, _ = self.runner(["inspect", str(work / "v.dwg"), "--json"])
        back = (ins.get("inspect") or ins).get("entity_types") or {}
        _, d = native_blocks_dims_row(res, {"INSERT": 6, "DIMENSION": 11}, back)
        self.assertEqual(d["import_mode"], "visual")
        self.assertFalse(d["recover_regression"])


if __name__ == "__main__":
    unittest.main()
