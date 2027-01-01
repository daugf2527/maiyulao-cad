"""Tests for scripts/ci/verify_reason_codes_frozen.py (frozen reason-code hard gate).

Positive cases: the real registry against itself, and a clean V{n+1} append done the
way the repository does it (the old newest literal becomes a ``split_at`` prefix).
Negative cases: renaming, reordering, deleting or truncating a published code,
deleting a snapshot, shortening a prefix, a version bump without a snapshot, a
version decrease, and an unrecognized declaration form (fail closed).
"""
from __future__ import annotations

import importlib.util
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
SCRIPT = REPO / "scripts" / "ci" / "verify_reason_codes_frozen.py"
_spec = importlib.util.spec_from_file_location("verify_reason_codes_frozen", SCRIPT)
gate = importlib.util.module_from_spec(_spec)
sys.modules["verify_reason_codes_frozen"] = gate
_spec.loader.exec_module(gate)

REAL = (REPO / gate.REGISTRY).read_text(encoding="utf-8")


def _newest(text: str) -> int:
    version, snaps = gate.parse_registry(text, "t")
    return max(snaps)


def append_version(text: str, code: str = "brand_new_code") -> str:
    """Append FROZEN_V{n+1} exactly like the repository's own version bumps."""
    version, snaps = gate.parse_registry(text, "t")
    n = max(snaps)
    count = len(snaps[n])
    # Every alias that pointed at the old newest literal now points at the new one.
    text = re.sub(rf"FROZEN_V{n}(\s*\.\s*split_at)", rf"FROZEN_V{n + 1}\1", text)
    text = text.replace(
        f"pub const FROZEN_V{n}: &[&str] = &[",
        f"pub const FROZEN_V{n}: &[&str] = FROZEN_V{n + 1}.split_at({count}).0;\n\n"
        f"/// V{n + 1} appended only `{code}`.\npub const FROZEN_V{n + 1}: &[&str] = &[",
        1,
    )
    last = snaps[n][-1]
    text = text.replace(f'    "{last}",\n];', f'    "{last}",\n    "{code}",\n];', 1)
    return re.sub(
        r"(pub const REASON_CODES_VERSION: u32 = )\d+;", rf"\g<1>{version + 1};", text, count=1
    )


class ParseTests(unittest.TestCase):
    def test_real_registry_resolves_contiguous_append_only_chain(self) -> None:
        version, snaps = gate.parse_registry(REAL, "real")
        self.assertEqual(version, max(snaps))
        self.assertEqual(gate.check_chain(version, snaps, "real"), [])
        self.assertEqual(sorted(snaps), list(range(1, max(snaps) + 1)))

    def test_unrecognized_declaration_form_fails_closed(self) -> None:
        n = _newest(REAL)
        bad = REAL.replace(f"pub const FROZEN_V{n}: &[&str] = &[", f"pub const FROZEN_V{n}: &[&str] = &ALL_CODES[", 1)
        with self.assertRaises(gate.GateError):
            gate.compare(REAL, bad)

    def test_alias_past_end_of_parent_fails(self) -> None:
        bad = re.sub(r"(FROZEN_V1: &\[&str\] = FROZEN_V\d+\.split_at\()\d+", r"\g<1>100000", REAL, count=1)
        with self.assertRaises(gate.GateError):
            gate.parse_registry(bad, "t")


class CompareTests(unittest.TestCase):
    def assertFails(self, head: str, needle: str, base: str = REAL) -> None:
        try:
            errors = gate.compare(base, head)
        except gate.GateError as exc:
            errors = [str(exc)]
        self.assertTrue(errors, "gate unexpectedly passed")
        self.assertTrue(any(needle in e for e in errors), errors)

    def test_identical_passes(self) -> None:
        self.assertEqual(gate.compare(REAL, REAL), [])

    def test_clean_version_append_passes(self) -> None:
        head = append_version(REAL)
        self.assertNotEqual(head, REAL)
        self.assertEqual(gate.compare(REAL, head), [])
        # Two consecutive appends (e.g. stacked merges) stay legal too.
        self.assertEqual(gate.compare(REAL, append_version(head, "another_code")), [])

    def test_renaming_newest_published_code_fails(self) -> None:
        n = _newest(REAL)
        last = gate.parse_registry(REAL, "t")[1][n][-1]
        self.assertFails(REAL.replace(f'    "{last}",\n];', '    "renamed_code",\n];', 1), f"FROZEN_V{n} changed")

    def test_renaming_v1_code_everywhere_fails_for_every_snapshot(self) -> None:
        first = gate.parse_registry(REAL, "t")[1][1][0]
        head = REAL.replace(f'    "{first}",\n', '    "renamed_first",\n', 1)
        errors = gate.compare(REAL, head)
        self.assertTrue(any("FROZEN_V1 changed" in e for e in errors), errors)
        self.assertEqual(sum("changed" in e for e in errors), len(gate.parse_registry(REAL, "t")[1]))

    def test_appending_to_published_literal_without_new_version_fails(self) -> None:
        n = _newest(REAL)
        last = gate.parse_registry(REAL, "t")[1][n][-1]
        head = REAL.replace(f'    "{last}",\n];', f'    "{last}",\n    "sneaky",\n];', 1)
        self.assertFails(head, f"FROZEN_V{n} changed")

    def test_reordering_published_codes_fails(self) -> None:
        codes = gate.parse_registry(REAL, "t")[1][_newest(REAL)]
        a, b = codes[3], codes[4]
        head = REAL.replace(f'    "{a}",\n    "{b}",\n', f'    "{b}",\n    "{a}",\n', 1)
        self.assertFails(head, "changed")

    def test_removing_published_code_fails(self) -> None:
        codes = gate.parse_registry(REAL, "t")[1][_newest(REAL)]
        head = REAL.replace(f'    "{codes[-2]}",\n', "", 1)
        self.assertFails(head, "changed")

    def test_shortening_a_prefix_fails(self) -> None:
        head = re.sub(r"(FROZEN_V2: &\[&str\] = FROZEN_V\d+\.split_at\()(\d+)",
                      lambda m: f"{m.group(1)}{int(m.group(2)) - 1}", REAL, count=1)
        self.assertFails(head, "FROZEN_V2")

    def test_deleting_a_snapshot_fails(self) -> None:
        head = re.sub(r"^pub const FROZEN_V3: [^\n]*\n", "", REAL, count=1, flags=re.M)
        self.assertFails(head, "FROZEN_V3 was deleted")

    def test_version_bump_without_snapshot_fails(self) -> None:
        version, _ = gate.parse_registry(REAL, "t")
        head = REAL.replace(f"REASON_CODES_VERSION: u32 = {version};", f"REASON_CODES_VERSION: u32 = {version + 1};", 1)
        self.assertFails(head, "REASON_CODES_VERSION is")

    def test_version_decrease_fails(self) -> None:
        base = append_version(REAL)
        self.assertFails(REAL, "was deleted", base=base)
        self.assertFails(REAL, "decreased", base=base)


class CliTests(unittest.TestCase):
    def run_cli(self, *args: str) -> subprocess.CompletedProcess:
        return subprocess.run([sys.executable, str(SCRIPT), *args], cwd=REPO, capture_output=True, text=True)

    def test_files_mode(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            base, ok, bad = (Path(tmp) / name for name in ("base.rs", "ok.rs", "bad.rs"))
            base.write_text(REAL, encoding="utf-8")
            ok.write_text(append_version(REAL), encoding="utf-8")
            first = gate.parse_registry(REAL, "t")[1][1][0]
            bad.write_text(REAL.replace(f'    "{first}",\n', '    "renamed",\n', 1), encoding="utf-8")
            self.assertEqual(self.run_cli("--base-file", str(base), "--head-file", str(ok)).returncode, 0)
            res = self.run_cli("--base-file", str(base), "--head-file", str(bad))
            self.assertEqual(res.returncode, 1)
            self.assertIn("::error title=Frozen reason codes::", res.stdout)

    def test_base_ref_mode_against_head(self) -> None:
        res = self.run_cli("--base-ref", "HEAD")
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)

    def test_missing_base_ref_fails_closed(self) -> None:
        res = self.run_cli("--base-ref", "refs/does/not/exist")
        self.assertEqual(res.returncode, 1)


if __name__ == "__main__":
    unittest.main()
