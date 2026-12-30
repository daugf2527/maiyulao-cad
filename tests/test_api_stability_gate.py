"""cad_eval 公开接口稳定性与弃用门禁的正反例（Refs #1213）。

纯标准库，``python3 -m unittest tests/test_api_stability_gate.py`` 数秒内完成；pytest 同样收集。
每个反例在临时目录复制门禁读取的真实文件后只改一处，确认门禁报出对应规则且真实仓库本身通过。
"""
from __future__ import annotations

import importlib.util
import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
GATE_SCRIPT = REPO_ROOT / "scripts/ci/verify_api_stability.py"

_spec = importlib.util.spec_from_file_location("verify_api_stability", GATE_SCRIPT)
assert _spec is not None and _spec.loader is not None
gate = importlib.util.module_from_spec(_spec)
sys.modules["verify_api_stability"] = gate
_spec.loader.exec_module(gate)

INPUTS = (
    gate.SURFACE, gate.HOST_SRC, gate.DTS, gate.CLI_SRC, gate.MCP_SRC, gate.CARGO, gate.CHANGELOG,
    *(p for p in gate.AGENT_DOCS if (REPO_ROOT / p).is_file()),
)
# 已登记弃用的输出字段要在 Rust 源码中仍以字面量出现；只复制含这些字面量的真实源码。
_FIELD_LITERALS = tuple(
    '"' + e["name"] + '"' for e in json.loads((REPO_ROOT / gate.SURFACE).read_text(encoding="utf-8"))["deprecated"]
    if e["kind"] == "output_field"
)
FIELD_SOURCES = tuple(sorted({
    p.relative_to(REPO_ROOT).as_posix()
    for p in (REPO_ROOT / gate.RUST_ROOT).rglob("*.rs")
    if any(lit in p.read_text(encoding="utf-8", errors="replace") for lit in _FIELD_LITERALS)
} - set(INPUTS)))


class ApiStabilityGateTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        for rel in (*INPUTS, *FIELD_SOURCES):
            dst = self.root / rel
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(REPO_ROOT / rel, dst)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    # ---- helpers -------------------------------------------------------
    def _replace(self, rel: str, old: str, new: str) -> None:
        path = self.root / rel
        text = path.read_text(encoding="utf-8")
        self.assertIn(old, text, f"fixture drift: {old!r} not in {rel}")
        path.write_text(text.replace(old, new, 1), encoding="utf-8")

    def _surface(self) -> dict:
        return json.loads((self.root / gate.SURFACE).read_text(encoding="utf-8"))

    def _write_surface(self, data: dict) -> None:
        (self.root / gate.SURFACE).write_text(json.dumps(data, ensure_ascii=False, indent=2), encoding="utf-8")

    def _set_version(self, version: str) -> None:
        cargo = self.root / gate.CARGO
        current = gate._read_toml_package_version(cargo)
        self._replace(gate.CARGO, f'version = "{current}"', f'version = "{version}"')

    def _errors(self) -> list[str]:
        return gate.check(self.root)[0]

    def _assert_rule(self, rule: str, needle: str = "") -> None:
        hits = [e for e in self._errors() if f"[{rule}]" in e and needle in e]
        self.assertTrue(hits, f"expected [{rule}] {needle!r}, got {self._errors()}")

    def _deprecate_export(self, name: str, since: str = "14.0.0", removal: str = "15.0.0") -> dict:
        data = self._surface()
        data["stable"]["cad_export"].remove(name)
        entry = {"kind": "cad_export", "name": name, "since": since, "removal": removal,
                 "replacement": "cad.dts()", "changelog_ref": f"cad.{name}()"}
        data["deprecated"].append(entry)
        self._write_surface(data)
        return entry

    # ---- positive ------------------------------------------------------
    def test_real_repository_passes(self) -> None:
        errors, _ = gate.check(REPO_ROOT)
        self.assertEqual(errors, [])

    def test_parsers_read_real_surface(self) -> None:
        self.assertIn("booleanPolygons", gate.code_cad_exports(REPO_ROOT))
        verbs = gate.code_cli_verbs(REPO_ROOT)
        self.assertTrue({"inspect", "eval", "mcp", "web"} <= verbs)
        self.assertNotIn("schema", verbs)
        self.assertEqual(gate.code_mcp_tools(REPO_ROOT), {"cad_eval"})

    def test_well_formed_deprecation_passes_and_notices_when_due(self) -> None:
        self._deprecate_export("help")
        help_doc = "  /** Return a compact (<= 2 KiB) 4-module directory when called with no topic, or slice `compiler.d.ts` by module (`'view' | 'draw' | 'pdf' | 'qa'`), symbol (`'importPdf'`), or member (`'Drawing.circle'`). */"
        self._replace(gate.DTS, f"{help_doc}\n  function help",
                      f"{help_doc[:-3]} @deprecated since 14.0.0, removal 15.0.0; use cad.dts() */\n  function help")
        self._replace(gate.CHANGELOG, "## [14.0.0]", "## [14.0.0]\n\n- Deprecated `cad.help()`; use `cad.dts()`.\n")
        errors, notices = gate.check(self.root)
        self.assertEqual(errors, [])
        self.assertFalse(any("help" in n for n in notices), notices)
        self._set_version("15.0.0")
        self._replace(gate.CHANGELOG, "## [Unreleased]", "## [15.0.0]")
        errors, notices = gate.check(self.root)
        self.assertEqual(errors, [])
        self.assertTrue(any("[API-REMOVAL-DUE]" in n and "help" in n for n in notices))

    def test_retirement_note_with_marker_is_allowed(self) -> None:
        self._replace("skills/maiyulao-cad/SKILL.md", "## 4.", "Old `cad_query` was removed; use `cad_eval`.\n\n## 4.")
        self.assertEqual(self._errors(), [])

    def test_experimental_minor_removal_without_breaking_marker_passes(self) -> None:
        data = self._surface()
        data["removed"].append({"kind": "cli_verb", "name": "legacy-x", "version": "13.5.0", "tier": "experimental",
                                "replacement": "maiyulao-cad query", "changelog_ref": "16 个隐藏旧 CLI 子命令"})
        self._write_surface(data)
        self.assertEqual(self._errors(), [])

    # ---- negative: surface vs code ------------------------------------
    def test_unregistered_new_export_fails(self) -> None:
        self._replace(gate.HOST_SRC, '    "help",\n];', '    "help",\n    "newThing",\n];')
        self._assert_rule("API-UNREGISTERED", "cad_export:newThing")

    def test_stable_export_removed_without_deprecation_fails(self) -> None:
        self._replace(gate.HOST_SRC, '    "match",\n', "")
        self._assert_rule("API-STABLE-REMOVED", "cad_export:match")

    def test_hidden_cli_verb_counts_as_removed(self) -> None:
        self._replace(gate.CLI_SRC, "    Web(Box<WebArgs>),", "    #[command(hide = true)]\n    Web(Box<WebArgs>),")
        self._assert_rule("API-STABLE-REMOVED", "cli_verb:web")

    def test_new_mcp_tool_must_be_registered(self) -> None:
        self._replace(gate.MCP_SRC, 'json!([{\n        "name": "cad_eval",', 'json!([{\n        "name": "cad_extra",\n    }, {\n        "name": "cad_eval",')
        self._assert_rule("API-UNREGISTERED", "mcp_tool:cad_extra")

    def test_reviving_removed_name_fails(self) -> None:
        self._replace(gate.HOST_SRC, '    "help",\n];', '    "help",\n    "schema",\n];')
        self._assert_rule("API-SURFACE-STALE", "cad_export:schema")

    def test_deprecated_removed_before_announced_major_fails(self) -> None:
        self._deprecate_export("match")
        self._replace(gate.HOST_SRC, '    "match",\n', "")
        self._assert_rule("API-REMOVED-EARLY", "cad_export:match")

    def test_deprecated_output_field_dropped_early_fails(self) -> None:
        data = self._surface()
        data["deprecated"].append({"kind": "output_field", "name": "zz_field_not_in_rust", "since": "14.0.0",
                                   "removal": "15.0.0", "replacement": "degraded", "changelog_ref": "needs_oda_fallback"})
        self._write_surface(data)
        self._assert_rule("API-REMOVED-EARLY", "output_field:zz_field_not_in_rust")

    # ---- negative: version linkage -------------------------------------
    def test_removal_must_be_a_later_major(self) -> None:
        for removal in ("14.9.0", "14.0.0", "15.1.0"):
            with self.subTest(removal=removal):
                self.tearDown()
                self.setUp()
                self._deprecate_export("help", removal=removal)
                self._assert_rule("API-DEPRECATION-WINDOW", "help")

    def test_stable_removal_in_minor_fails(self) -> None:
        data = self._surface()
        entry = next(e for e in data["removed"] if e["name"] == "schema" and e["kind"] == "cad_export")
        entry["version"] = "13.1.0"
        self._write_surface(data)
        self._assert_rule("API-BREAKING-MINOR", "schema")

    def test_entry_missing_replacement_fails(self) -> None:
        data = self._surface()
        data["deprecated"][0]["replacement"] = ""
        self._write_surface(data)
        self._assert_rule("API-SURFACE-SCHEMA", "replacement")

    def test_duplicate_registration_fails(self) -> None:
        data = self._surface()
        data["experimental"]["cad_export"].append("open")
        self._write_surface(data)
        self._assert_rule("API-SURFACE-SCHEMA", "cad_export:open")

    # ---- negative: dts / changelog / docs ------------------------------
    def test_deprecated_export_without_dts_tag_fails(self) -> None:
        self._deprecate_export("help")
        self._replace(gate.CHANGELOG, "## [14.0.0]", "## [14.0.0]\n\n- Deprecated `cad.help()`.\n")
        self._assert_rule("API-DTS-DEPRECATED", "cad.help")

    def test_unregistered_dts_tag_and_bad_format_fail(self) -> None:
        help_doc = "  /** Return a compact (<= 2 KiB) 4-module directory when called with no topic, or slice `compiler.d.ts` by module (`'view' | 'draw' | 'pdf' | 'qa'`), symbol (`'importPdf'`), or member (`'Drawing.circle'`). */"
        self._replace(gate.DTS, help_doc, f"{help_doc[:-3]} @deprecated use dts */")
        errors = self._errors()
        self.assertTrue(any("[API-DTS-DEPRECATED]" in e and "since X.Y.Z" in e for e in errors), errors)
        self.assertTrue(any("[API-DTS-DEPRECATED]" in e and "cad.help" in e for e in errors), errors)

    def test_future_deprecation_must_be_in_unreleased(self) -> None:
        self._deprecate_export("help", since="14.1.0")
        help_doc = "  /** Return a compact (<= 2 KiB) 4-module directory when called with no topic, or slice `compiler.d.ts` by module (`'view' | 'draw' | 'pdf' | 'qa'`), symbol (`'importPdf'`), or member (`'Drawing.circle'`). */"
        self._replace(gate.DTS, help_doc,
                      f"{help_doc[:-3]} @deprecated since 14.1.0, removal 15.0.0; use cad.dts() */")
        cl = self.root / gate.CHANGELOG
        cl.write_text(cl.read_text(encoding="utf-8").replace("cad.help()", "progressive help"), encoding="utf-8")
        self._assert_rule("API-CHANGELOG", "[Unreleased]")

    def test_breaking_removal_needs_marker(self) -> None:
        self._replace(gate.CHANGELOG, "### 升级前请检查调用方式", "### 调用方式")
        self._replace(gate.CHANGELOG, "**Breaking — Retire", "**Retire")
        self._assert_rule("API-CHANGELOG", "破坏性")

    def test_doc_mentions_removed_tool_without_marker_fails(self) -> None:
        self._replace("skills/maiyulao-cad/SKILL.md", "## 4.", "Call `cad_query` for search.\n\n## 4.")
        self._assert_rule("API-DOC-SYNC", "cad_query")

    def test_doc_mentions_removed_flag_without_marker_fails(self) -> None:
        self._replace("llms-install.md", "## Community", 'Pin `"args": ["mcp", "--profile", "core"]`.\n\n## Community')
        self._assert_rule("API-DOC-SYNC", "--profile")

    def test_doc_unknown_cad_call_fails(self) -> None:
        self._replace("skills/maiyulao-cad/SKILL.md", "## 4.", "Use `cad.schema()` or `cad.fooBar(x)`.\n\n## 4.")
        errors = self._errors()
        self.assertTrue(any("cad.fooBar(" in e for e in errors), errors)
        self.assertTrue(any("cad.schema(" in e for e in errors), errors)

    def test_missing_input_is_reported_not_crashing(self) -> None:
        (self.root / gate.MCP_SRC).unlink()
        self._assert_rule("API-GATE-INPUT", "mcp_stdio.rs")



class ApiStabilityCiWiringTest(unittest.TestCase):
    """`static-gates` 与其他 PR 同改时若冲突只保留一侧，会悄悄丢掉本门禁及其自测。"""

    CMDS = (
        "python3 scripts/ci/verify_api_stability.py",
        "python3 -m unittest tests/test_api_stability_gate.py",
    )

    @staticmethod
    def _wired(text: str, cmd: str) -> bool:
        if "\n  static-gates:" not in text:
            return False
        static = text.split("\n  static-gates:", 1)[1].split("\n  changes:", 1)[0]
        return "if:" not in static and any(line.strip() == cmd for line in static.splitlines())

    def test_ci_runs_gate_and_selftest_unconditionally(self) -> None:
        text = (REPO_ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        for cmd in self.CMDS:
            self.assertTrue(self._wired(text, cmd), cmd)

    def test_dropping_either_line_is_detected(self) -> None:
        text = (REPO_ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        for cmd in self.CMDS:
            dropped = "\n".join(l for l in text.splitlines() if l.strip() != cmd)
            self.assertFalse(self._wired(dropped, cmd), cmd)

if __name__ == "__main__":
    unittest.main()
