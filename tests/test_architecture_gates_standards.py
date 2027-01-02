"""Unit tests for the industrial Rust engineering standards P2 ratchet gates (#286).

Runs purely in Python stdlib (`python3 -m unittest tests/test_architecture_gates_standards.py`)
in <0.2s and is also collected automatically by pytest in CI.
"""
from __future__ import annotations

import importlib.util
import os
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
GATE_SCRIPT = REPO_ROOT / "scripts/ci/verify_architecture_gates.py"

_spec = importlib.util.spec_from_file_location("verify_architecture_gates", GATE_SCRIPT)
assert _spec is not None and _spec.loader is not None
vag = importlib.util.module_from_spec(_spec)
sys.modules["verify_architecture_gates"] = vag
_spec.loader.exec_module(vag)


def _write(root: Path, rel: str, content: str) -> Path:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    return path


class TestShadowParserDependencies(unittest.TestCase):
    def test_workspace_aliases_and_target_tables(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "rust/cadpeek_rs/Cargo.toml", """
[workspace.dependencies]
drawing = { package = "acadrust", version = "1" }
unused = { package = "hayro", version = "1" }
""")
            _write(root, "rust/crates/cad-web/Cargo.toml", """
[dependencies]
drawing = { workspace = true, optional = true }
[build-dependencies.pdf]
package = "lopdf"
version = "0.48"
[target.'cfg(windows)'.dependencies]
engine = { package = "hayro-interpret", version = "0.10" }
[dev-dependencies]
hayro = "1"
""")
            errors = vag.check_shadow_parser_dependencies(root)
            self.assertEqual(len(errors), 4)
            for error in errors:
                self.assertIn("[P2-SHADOW-PARSER-FULL]", error)
                self.assertIn("rust/crates/cad-web/Cargo.toml", error)
            for location, package in (
                ("dependencies.drawing", "acadrust"),
                ("build-dependencies.pdf", "lopdf"),
                ("cfg(windows).dependencies.engine", "hayro-interpret"),
                ("dev-dependencies.hayro", "hayro"),
            ):
                self.assertTrue(any(location in e and f"`{package}`" in e for e in errors), errors)

    def test_exceptions_are_per_path_and_parser(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "rust/cadpeek_rs/Cargo.toml", """
[workspace.dependencies]
acadrust = "1"
[dependencies]
acadrust.workspace = true
hayro-interpret = "0.10"
lopdf = "0.48"
""")
            _write(root, "rust/crates/cad-kernel/Cargo.toml", """
[dependencies]
acadrust.workspace = true
lopdf = "0.48"
""")
            _write(root, "rust/plugins/extra/Cargo.toml", """
[package]
name = "cad-kernel"
[dependencies]
acadrust = "1"
""")
            errors = vag.check_shadow_parser_dependencies(root)
            self.assertEqual(len(errors), 2)
            self.assertTrue(any("cad-kernel/Cargo.toml" in e and "`lopdf`" in e for e in errors))
            self.assertTrue(any("extra/Cargo.toml" in e and "`acadrust`" in e for e in errors))

    def test_metadata_comments_and_build_artifacts_are_not_dependencies(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "rust/cadpeek_rs/Cargo.toml", "[workspace]\n")
            _write(root, "rust/crates/cad-web/Cargo.toml", """
[package.metadata]
lopdf = "1"
[dependencies]
# acadrust.workspace = true
lopdf = { package = "other-crate", version = "1" }
hayrotools = "1"
""")
            _write(root, "rust/cadpeek_rs/target/generated/Cargo.toml", "not valid toml")
            self.assertEqual(vag.check_shadow_parser_dependencies(root), [])

    def test_manifest_parse_failure_is_reported(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "rust/cadpeek_rs/Cargo.toml", "[dependencies\n")
            errors = vag.check_shadow_parser_dependencies(root)
            self.assertEqual(len(errors), 1)
            self.assertIn("rust/cadpeek_rs/Cargo.toml", errors[0])

    def test_scans_crates_outside_rust_and_binds_eval_exception_to_its_path(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "rust/cadpeek_rs/Cargo.toml", "[workspace]\n")
            _write(root, "scripts/eval/cad3d/Cargo.toml", """
[workspace]
[dependencies]
acadrust = { git = "https://example.invalid/acadrust.git", rev = "26fd980" }
lopdf = "0.48"
""")
            _write(root, "scripts/eval/polygonize/Cargo.toml", """
[workspace]
[dependencies]
acadrust = "1"
""")
            _write(root, "tools/dwg-probe/Cargo.toml", """
[package]
name = "cad3d-eval"
[dependencies]
dwg = { package = "acadrust", version = "1" }
""")
            _write(root, "web/node_modules/pkg/Cargo.toml", "[dependencies]\nlopdf = \"1\"\n")
            _write(root, ".cache_public_dwgs/x/Cargo.toml", "[dependencies]\nlopdf = \"1\"\n")
            errors = vag.check_shadow_parser_dependencies(root)
            self.assertEqual(len(errors), 3, errors)
            self.assertTrue(any("scripts/eval/cad3d/Cargo.toml" in e and "`lopdf`" in e for e in errors))
            self.assertTrue(any("scripts/eval/polygonize/Cargo.toml" in e and "`acadrust`" in e for e in errors))
            self.assertTrue(any("tools/dwg-probe/Cargo.toml" in e and "dependencies.dwg" in e for e in errors))
            self.assertFalse(any("node_modules" in e or ".cache_public_dwgs" in e for e in errors))

    def test_malformed_dependency_tables_are_reported_not_raised(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "rust/cadpeek_rs/Cargo.toml", "[workspace]\n")
            _write(root, "rust/crates/a/Cargo.toml", 'dependencies = "x"\n')
            _write(root, "rust/crates/b/Cargo.toml", 'target = "x"\n')
            _write(root, "rust/crates/c/Cargo.toml", "[target.'cfg(unix)']\ndev-dependencies = 1\n")
            _write(root, "rust/crates/d/Cargo.toml", "target = { 'cfg(unix)' = 1 }\n")
            _write(root, "rust/crates/e/Cargo.toml", "[dependencies]\nx = { package = 1 }\nlopdf = \"1\"\n")
            errors = vag.check_shadow_parser_dependencies(root)
            self.assertEqual(len(errors), 6, errors)
            for rel, location in (
                ("crates/a/", "[dependencies]"),
                ("crates/b/", "[target]"),
                ("crates/c/", "[target.cfg(unix).dev-dependencies]"),
                ("crates/d/", "[target.cfg(unix)]"),
                ("crates/e/", "[dependencies.x]"),
            ):
                self.assertTrue(
                    any(rel in e and location in e and "not a valid dependency table" in e for e in errors),
                    (rel, errors),
                )
            self.assertTrue(any("crates/e/" in e and "`lopdf`" in e for e in errors))

    def test_workspace_inheritance_resolves_against_the_owning_workspace(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "rust/cadpeek_rs/Cargo.toml", """
[workspace.dependencies]
engine = { package = "hayro", version = "1" }
parse = "1"
""")
            # Explicit `package.workspace` points at the main workspace.
            _write(root, "rust/crates/cad-web/Cargo.toml", """
[package]
workspace = "../../cadpeek_rs"
[dependencies]
engine.workspace = true
""")
            # A nested workspace with the same alias bound to a harmless crate.
            _write(root, "tools/ws/Cargo.toml", """
[workspace]
members = ["member"]
[workspace.dependencies]
engine = "1"
parse = { package = "lopdf", version = "0.48" }
""")
            _write(root, "tools/ws/member/Cargo.toml", """
[dependencies]
engine.workspace = true
parse.workspace = true
""")
            errors = vag.check_shadow_parser_dependencies(root)
            self.assertEqual(len(errors), 2, errors)
            self.assertTrue(any("cad-web/Cargo.toml" in e and "`hayro`" in e for e in errors))
            self.assertTrue(any("tools/ws/member/Cargo.toml" in e and "dependencies.parse" in e
                                and "`lopdf`" in e for e in errors))
            self.assertFalse(any("dependencies.engine" in e and "tools/ws/member" in e for e in errors))

    def test_windows_workspace_paths_resolve_parser_aliases_on_every_runner(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "tools/ws/Cargo.toml", """
[workspace]
members = ["member"]
[workspace.dependencies]
reader = { package = "lopdf", version = "0.48" }
hayro = { package = "other-crate", version = "1" }
""")
            for workspace in ("..", "..\\", ".\\..", "./..\\"):
                with self.subTest(workspace=workspace):
                    _write(root, "tools/ws/member/Cargo.toml", f"""
[package]
name = "member"
version = "0.1.0"
workspace = '{workspace}'
[dependencies]
reader.workspace = true
hayro.workspace = true
""")
                    errors = vag.check_shadow_parser_dependencies(root)
                    self.assertEqual(len(errors), 1, errors)
                    self.assertIn("tools/ws/member/Cargo.toml [dependencies.reader]", errors[0])
                    self.assertIn("`lopdf`", errors[0])

    def test_case_folded_workspace_path_resolves_like_cargo_on_windows(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "rust/cadpeek_rs/Cargo.toml", """
[workspace.dependencies]
drawing = { package = "acadrust", version = "1" }
""")
            for workspace in ("..\\..\\CadPeek_rs", "../../CADPEEK_RS", "..\\..\\cadpeek_rs"):
                with self.subTest(workspace=workspace):
                    _write(root, "rust/crates/cad-web/Cargo.toml", f"""
[package]
name = "cad-web"
version = "0.1.0"
workspace = '{workspace}'
[dependencies]
drawing.workspace = true
""")
                    errors = vag.check_shadow_parser_dependencies(root)
                    # The alias is resolved (no workspace error) and the renamed parser is caught.
                    self.assertEqual(len(errors), 1, errors)
                    self.assertIn("rust/crates/cad-web/Cargo.toml [dependencies.drawing]", errors[0])
                    self.assertIn("`acadrust`", errors[0])

    def test_case_folded_workspace_path_prefers_exact_and_rejects_ambiguity(self) -> None:
        member = {"package": {"workspace": "../WS"}}
        ws = {"workspace": {}}
        # An exact key wins over a case-folded sibling.
        self.assertEqual(
            vag._workspace_root("tools/m/Cargo.toml",
                                {"tools/m/Cargo.toml": member, "tools/WS/Cargo.toml": ws,
                                 "tools/ws/Cargo.toml": ws}),
            "tools/WS/Cargo.toml",
        )
        # Two workspace roots that differ only by case cannot be told apart: fail closed.
        member = {"package": {"workspace": "../Ws"}}
        with self.assertRaises(ValueError):
            vag._workspace_root("tools/m/Cargo.toml",
                                {"tools/m/Cargo.toml": member, "tools/WS/Cargo.toml": ws,
                                 "tools/ws/Cargo.toml": ws})
        # A case-folded match that is not a `[workspace]` is never chosen.
        with self.assertRaises(ValueError):
            vag._workspace_root("tools/m/Cargo.toml",
                                {"tools/m/Cargo.toml": member, "tools/ws/Cargo.toml": {"package": {}}})

    def test_unresolvable_explicit_workspace_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "tools/ws/Cargo.toml", """
[workspace]
members = ["member"]
[workspace.dependencies]
reader = { package = "lopdf", version = "0.48" }
""")
            # A sibling crate that exists but is not a workspace root.
            _write(root, "tools/ws/plain/Cargo.toml", """
[package]
name = "plain"
version = "0.1.0"
""")
            for workspace in (
                "'/abs/tools/ws'",        # absolute POSIX path
                "'C:\\repo\\tools\\ws'",  # absolute Windows path
                "'../missing'",           # path that does not exist
                "'../../../..'",          # escapes the repository
                "'../plain'",             # manifest without [workspace]
                "true",                   # not a path string
            ):
                with self.subTest(workspace=workspace):
                    _write(root, "tools/ws/member/Cargo.toml", f"""
[package]
name = "member"
version = "0.1.0"
workspace = {workspace}
[dependencies]
reader.workspace = true
hayro-direct = {{ package = "hayro", version = "1" }}
""")
                    errors = vag.check_shadow_parser_dependencies(root)
                    self.assertEqual(len(errors), 3, errors)
                    self.assertTrue(any(
                        e.startswith("[P2-SHADOW-PARSER-FULL] tools/ws/member/Cargo.toml:")
                        and "package.workspace" in e for e in errors), errors)
                    # The inherited alias is not read as the crate name `reader`.
                    self.assertTrue(any("dependencies.reader" in e and "workspace = true" in e
                                        for e in errors), errors)
                    # Own declarations are still scanned after the workspace error.
                    self.assertTrue(any("dependencies.hayro-direct" in e and "`hayro`" in e
                                        for e in errors), errors)

    def test_drive_qualified_and_rooted_workspace_paths_fail_closed_before_folding(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            # `C:\..\..\ws` under `tools/member` would lexically fold into this in-repo workspace.
            _write(root, "tools/ws/Cargo.toml", """
[workspace]
[workspace.dependencies]
reader = { package = "other-crate", version = "1" }
""")
            for workspace in ("C:\\..\\..\\ws", "C:/../../ws", "c:..\\ws", "\\..\\ws",
                              "\\\\server\\share\\ws", "\\\\?\\C:\\ws"):
                with self.subTest(workspace=workspace):
                    _write(root, "tools/member/Cargo.toml", f"""
[package]
name = "member"
version = "0.1.0"
workspace = '{workspace}'
[dependencies]
reader.workspace = true
""")
                    errors = vag.check_shadow_parser_dependencies(root)
                    self.assertEqual(len(errors), 2, errors)
                    self.assertTrue(any("tools/member/Cargo.toml:" in e and "absolute path" in e
                                        for e in errors), errors)
                    self.assertTrue(any("dependencies.reader" in e and "workspace = true" in e
                                        for e in errors), errors)
                    with self.assertRaises(ValueError):
                        vag._workspace_root("tools/member/Cargo.toml", {
                            "tools/member/Cargo.toml": {"package": {"workspace": workspace}},
                            "tools/ws/Cargo.toml": {"workspace": {}},
                        })

    def _symlink_or_skip(self, target: Path, link: Path) -> None:
        link.parent.mkdir(parents=True, exist_ok=True)
        try:
            os.symlink(target, link, target_is_directory=True)
        except (OSError, NotImplementedError) as exc:
            self.skipTest(f"directory symlinks unavailable: {exc}")

    def test_symlinked_workspace_path_uses_the_link_target_not_a_case_folded_sibling(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "rust/cadpeek_rs/Cargo.toml", """
[workspace.dependencies]
reader = { package = "lopdf", version = "0.48" }
""")
            # A different workspace whose name folds to the link's name.
            _write(root, "tools/WS/Cargo.toml", """
[workspace]
[workspace.dependencies]
reader = { package = "other-crate", version = "1" }
""")
            self._symlink_or_skip(root / "rust/cadpeek_rs", root / "tools/ws")
            _write(root, "tools/member/Cargo.toml", """
[package]
name = "member"
version = "0.1.0"
workspace = "../ws"
[dependencies]
reader.workspace = true
""")
            errors = vag.check_shadow_parser_dependencies(root)
            # The link opens the scanned main workspace, so the renamed `lopdf` is caught.
            self.assertEqual(len(errors), 1, errors)
            self.assertIn("tools/member/Cargo.toml [dependencies.reader]", errors[0])
            self.assertIn("`lopdf`", errors[0])

    def test_workspace_path_through_unscanned_or_dangling_link_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            outside = Path(td) / "target" / "real"  # skipped directory, never scanned
            _write(root, "target/real/Cargo.toml", """
[workspace]
[workspace.dependencies]
reader = { package = "lopdf", version = "0.48" }
""")
            _write(root, "tools/WS/Cargo.toml", """
[workspace]
[workspace.dependencies]
reader = { package = "other-crate", version = "1" }
""")
            _write(root, "tools/member/Cargo.toml", """
[package]
name = "member"
version = "0.1.0"
workspace = "../ws"
[dependencies]
reader.workspace = true
""")
            for label, target in (("unscanned", outside), ("dangling", root / "missing")):
                with self.subTest(link=label):
                    link = root / "tools/ws"
                    if os.path.lexists(link):
                        os.unlink(link)
                    self._symlink_or_skip(target, link)
                    errors = vag.check_shadow_parser_dependencies(root)
                    # Never silently resolved to the case-folded `tools/WS` sibling.
                    self.assertEqual(len(errors), 2, errors)
                    self.assertTrue(any("tools/member/Cargo.toml:" in e and "package.workspace" in e
                                        for e in errors), errors)
                    self.assertTrue(any("dependencies.reader" in e and "workspace = true" in e
                                        for e in errors), errors)

    def test_inherited_alias_missing_from_workspace_is_not_read_as_a_crate_name(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "tools/ws/Cargo.toml", """
[workspace]
[workspace.dependencies]
present = "1"
""")
            _write(root, "tools/ws/member/Cargo.toml", """
[dependencies]
present.workspace = true
reader = { workspace = true, optional = true }
[dev-dependencies]
lopdf.workspace = true
""")
            errors = vag.check_shadow_parser_dependencies(root)
            self.assertEqual(len(errors), 2, errors)
            for location in ("[dependencies.reader]", "[dev-dependencies.lopdf]"):
                self.assertTrue(any("tools/ws/member/Cargo.toml " + location in e
                                    and "does not define it" in e for e in errors), (location, errors))

    def test_main_manifest_is_scanned_against_its_declared_parsers(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            # Positive: the main crate keeps exactly the parsers it already declares.
            _write(root, "rust/cadpeek_rs/Cargo.toml", """
[workspace.dependencies]
acadrust = "1"
extra = { package = "hayro-syntax", version = "0.10" }
[dependencies]
acadrust = { workspace = true, features = ["render-compile"] }
hayro_interpret = "0.10"
lopdf = { version = "0.48", default-features = false }
[dev-dependencies]
extra.workspace = true
[target.'cfg(unix)'.build-dependencies]
Hayro = "1"
""")
            errors = vag.check_shadow_parser_dependencies(root)
            # Negative: a new parser crate in the main manifest is no longer waved through.
            self.assertEqual(len(errors), 2, errors)
            for error in errors:
                self.assertIn("rust/cadpeek_rs/Cargo.toml", error)
            self.assertTrue(any("dev-dependencies.extra" in e and "`hayro-syntax`" in e for e in errors))
            self.assertTrue(any("cfg(unix).build-dependencies.Hayro" in e for e in errors))

    def test_exceptions_do_not_widen_to_other_parsers(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "rust/cadpeek_rs/Cargo.toml", "[workspace]\n")
            _write(root, "rust/crates/cad-vm/Cargo.toml", """
[dependencies]
ACADRUST = "1"
pdf = { package = "LoPDF", version = "0.48" }
""")
            _write(root, "scripts/eval/cad3d/Cargo.toml", """
[workspace]
[dependencies]
acad_rust = { package = "acadrust", version = "1" }
engine = { package = "hayro-interpret", version = "0.10" }
""")
            errors = vag.check_shadow_parser_dependencies(root)
            self.assertEqual(len(errors), 2, errors)
            self.assertTrue(any("cad-vm/Cargo.toml" in e and "`LoPDF`" in e for e in errors))
            self.assertTrue(any("cad3d/Cargo.toml" in e and "`hayro-interpret`" in e for e in errors))

    def test_parser_list_is_centralized(self) -> None:
        self.assertEqual(vag.SHADOW_PARSER_CRATES, {"acadrust", "hayro", "lopdf"})
        self.assertTrue(vag._is_shadow_parser("hayro_syntax"))
        self.assertFalse(vag._is_shadow_parser("hayrotools"))

    def test_repository_manifests_pass(self) -> None:
        self.assertEqual(vag.check_shadow_parser_dependencies(REPO_ROOT), [])


class TestStandardsRatchetGatesP2(unittest.TestCase):
    def test_p2_no_broad_allow(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(
                root,
                "rust/cadpeek_rs/src/clean.rs",
                "// #![allow(clippy::all)]\n"
                "pub fn ok() -> i32 { 1 }\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    #![allow(warnings)]\n"
                "    #[test] fn t() {}\n"
                "}\n",
            )
            self.assertEqual(vag.check_no_broad_allow(root, {}), [])

            _write(
                root,
                "rust/cadpeek_rs/src/bad_inner.rs",
                "#![allow(clippy::all)]\npub fn bad() {}\n",
            )
            _write(
                root,
                "rust/crates/cad-demo/src/bad_outer.rs",
                "#[allow(warnings)]\npub fn bad2() {}\n",
            )
            errs = vag.check_no_broad_allow(root, {})
            self.assertEqual(len(errs), 2)
            self.assertTrue(all("[P2-NO-BROAD-ALLOW]" in e for e in errs))

            # Frozen allowlist passes at exact ceiling, fails if count increases, notices if cleaned to 0
            allow = {
                "rust/cadpeek_rs/src/bad_inner.rs": 1,
                "rust/crates/cad-demo/src/bad_outer.rs": 1,
                "rust/cadpeek_rs/src/clean.rs": 1,
            }
            notices: list[str] = []
            self.assertEqual(vag.check_no_broad_allow(root, allow, notices=notices), [])
            self.assertTrue(any("clean.rs" in n for n in notices))

            _write(
                root,
                "rust/cadpeek_rs/src/bad_inner.rs",
                "#![allow(clippy::all)]\n#![allow(dead_code)]\npub fn bad() {}\n",
            )
            errs_inc = vag.check_no_broad_allow(root, allow)
            self.assertEqual(len(errs_inc), 1)
            self.assertIn("[P2-NO-BROAD-ALLOW]", errs_inc[0])

    def test_p2_workspace_zero_unwrap(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(
                root,
                "rust/crates/cad-new/src/lib.rs",
                "pub fn safe(v: Option<i32>) -> i32 { v.unwrap_or(0) }\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    #[test] fn ok() { let _ = Some(1).unwrap(); panic!(\"test\"); }\n"
                "}\n",
            )
            self.assertEqual(vag.check_workspace_zero_unwrap(root, {}), [])

            _write(
                root,
                "rust/crates/cad-new/src/bad.rs",
                "pub fn a(v: Option<i32>) -> i32 { v.unwrap() }\n"
                "pub fn b(v: Option<i32>) -> i32 { v.expect(\"boom\") }\n"
                "pub fn c() { todo!() }\n",
            )
            errs = vag.check_workspace_zero_unwrap(root, {})
            self.assertEqual(len(errs), 1)
            self.assertIn("[P2-WORKSPACE-ZERO-UNWRAP]", errs[0])
            self.assertIn("3 > 0", errs[0])

            # Legacy ceiling respected
            self.assertEqual(
                vag.check_workspace_zero_unwrap(root, {"rust/crates/cad-new/src/bad.rs": 3}),
                [],
            )
            self.assertEqual(
                len(vag.check_workspace_zero_unwrap(root, {"rust/crates/cad-new/src/bad.rs": 2})),
                1,
            )

    def test_p2_no_new_thread_local(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "rust/cadpeek_rs/src/ok.rs", "// thread_local! {}\npub fn x() {}\n")
            self.assertEqual(vag.check_no_new_thread_local(root, {}), [])

            _write(
                root,
                "rust/crates/cad-new/src/tls.rs",
                "thread_local! { static X: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }\n",
            )
            errs = vag.check_no_new_thread_local(root, {})
            self.assertEqual(len(errs), 1)
            self.assertIn("[P2-NO-NEW-THREAD-LOCAL]", errs[0])

    def test_p2_centralized_env_config(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "rust/cadpeek_rs/src/ok.rs", "pub fn cfg(flag: bool) -> bool { flag }\n")
            _write(
                root,
                "rust/crates/cad-runtime/src/runtime_config.rs",
                "pub struct RuntimeConfig { pub ok: bool }\n"
                "impl RuntimeConfig { pub fn from_env() -> Self { Self { ok: std::env::var_os(\"MAIYULAO_OK\").is_some() } } }\n",
            )
            self.assertEqual(vag.check_centralized_env_config(root, {}), [])

            # Arbitrary string-key pass-through wrapper inside runtime_config.rs must FAIL
            _write(
                root,
                "rust/crates/cad-runtime/src/runtime_config.rs",
                "pub fn var(k: &str) -> Option<String> { std::env::var(k).ok() }\n",
            )
            errs_wrap = vag.check_centralized_env_config(root, {})
            self.assertEqual(len(errs_wrap), 1)
            self.assertIn("pass-through", errs_wrap[0])

            # Reset boundary to clean typed config and verify scattered caller fails
            _write(
                root,
                "rust/crates/cad-runtime/src/runtime_config.rs",
                "pub struct RuntimeConfig;\n",
            )
            _write(
                root,
                "rust/cadpeek_rs/src/leaky.rs",
                "pub fn f() -> Option<String> { std::env::var(\"FOO\").ok() }\n"
                "pub fn g() -> Option<std::ffi::OsString> { env::var_os(\"BAR\") }\n",
            )
            errs = vag.check_centralized_env_config(root, {})
            self.assertEqual(len(errs), 1)
            self.assertIn("[P2-CENTRALIZED-ENV-CONFIG]", errs[0])
            self.assertIn("2 > 0", errs[0])

    def test_p2_centralized_env_config_allows_only_listed_platform_path(self) -> None:
        self.assertEqual(vag.LEGACY_ENV_VAR_FILES, {})
        platform = 'pub fn p() -> Option<std::ffi::OsString> { std::env::var_os("ProgramFiles") }\n'
        other = 'pub fn q() -> Option<std::ffi::OsString> { std::env::var_os("CADPEEK_SHX_DIR") }\n'
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            shx = "rust/crates/cad-shx/src/lib.rs"
            _write(root, shx, platform)
            self.assertEqual(vag.check_centralized_env_config(root), [])

            # Any other variable in the same file, or the same variable elsewhere, still fails
            _write(root, shx, platform + other)
            _write(root, "rust/cadpeek_rs/src/leaky.rs", platform)
            errs = vag.check_centralized_env_config(root)
            self.assertEqual(len(errs), 2)
            self.assertTrue(all("1 > 0" in e for e in errs), errs)

    def test_p2_no_prod_cad_review_env(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(
                root,
                "rust/cadpeek_rs/src/clean.rs",
                "#[cfg(test)]\nmod tests { fn t() { let _ = \"CAD_REVIEW_FILE\"; } }\n",
            )
            self.assertEqual(vag.check_no_prod_cad_review_env(root), [])

            _write(
                root,
                "rust/cadpeek_rs/src/leaky.rs",
                "pub fn dbg() -> &'static str { \"CAD_REVIEW_RAW\" }\n",
            )
            errs = vag.check_no_prod_cad_review_env(root)
            self.assertEqual(len(errs), 1)
            self.assertIn("[P2-NO-PROD-CAD-REVIEW-ENV]", errs[0])

    def test_p2_no_silent_io_swallow(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            # Infallible fmt::Write on String and best-effort temp file cleanup must PASS
            _write(
                root,
                "rust/cadpeek_rs/src/ok.rs",
                "use std::fmt::Write;\n"
                "pub fn fmt_and_clean(p: &std::path::Path) -> String {\n"
                "    let mut s = String::new();\n"
                "    let _ = write!(s, \"ok\");\n"
                "    let _ = std::fs::remove_file(p);\n"
                "    s\n"
                "}\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    #[test] fn t() { let _ = std::fs::create_dir_all(\"/tmp/x\"); }\n"
                "}\n",
            )
            self.assertEqual(vag.check_no_silent_io_swallow(root, {}), [])

            _write(
                root,
                "rust/cadpeek_rs/src/bad_io.rs",
                "pub fn save(p: &std::path::Path, f: &mut std::fs::File, b: &mut [u8]) {\n"
                "    let _ = std::fs::create_dir_all(p);\n"
                "    let _ = f.read_exact(b);\n"
                "    let _ =\n"
                "        std::fs::write(p.join(\"a.txt\"), b\"x\");\n"
                "}\n",
            )
            errs = vag.check_no_silent_io_swallow(root, {})
            self.assertEqual(len(errs), 1)
            self.assertIn("[P2-NO-SILENT-IO-SWALLOW]", errs[0])
            self.assertIn("3 > 0", errs[0])

    def test_p2_no_nan_unsafe_sort(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(
                root,
                "rust/cadpeek_rs/src/ok.rs",
                "pub fn s(v: &mut [f64]) { v.sort_by(f64::total_cmp); }\n",
            )
            self.assertEqual(vag.check_no_nan_unsafe_sort(root, {}), [])

            _write(
                root,
                "rust/cadpeek_rs/src/bad.rs",
                "pub fn s1(v: &mut [f64]) { v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)); }\n"
                "pub fn s2(v: &mut [f64]) {\n"
                "    v.sort_by(|a, b| a.partial_cmp(b)\n"
                "        .unwrap_or(std::cmp::Ordering::Equal));\n"
                "}\n",
            )
            errs = vag.check_no_nan_unsafe_sort(root, {})
            self.assertEqual(len(errs), 1)
            self.assertIn("[P2-NO-NAN-UNSAFE-SORT]", errs[0])
            self.assertIn("2 > 0", errs[0])

    def test_p2_no_new_too_many_args(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "rust/cadpeek_rs/src/ok.rs", "pub fn f(a: i32) -> i32 { a }\n")
            self.assertEqual(vag.check_no_new_too_many_args(root, {}), [])

            _write(
                root,
                "rust/crates/cad-new/src/tma.rs",
                "#[allow(clippy::too_many_arguments)]\npub fn f(a: i32) -> i32 { a }\n",
            )
            errs = vag.check_no_new_too_many_args(root, {})
            self.assertEqual(len(errs), 1)
            self.assertIn("[P2-NO-NEW-TOO-MANY-ARGS]", errs[0])

    def test_p2_max_new_fn_lines(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            body_146 = "\n".join("    x += 1;" for _ in range(146))
            body_155 = "\n".join("    x += 1;" for _ in range(154))
            # Exact 150-line prod fn + 158-line test fn + multiline string with '{' -> must PASS
            _write(
                root,
                "rust/cadpeek_rs/src/ok.rs",
                "pub fn short_with_multiline_str(v: i32) -> String {\n"
                "    format!(\"hello {v} \\\n"
                "        world {}\", v)\n"
                "}\n"
                f"pub fn ok_len() -> i32 {{\n    let mut x = 0;\n{body_146}\n    x\n}}\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                f"    #[test] fn long_test() {{\n        let mut x = 0;\n{body_155}\n        assert!(x > 0);\n    }}\n"
                "}\n",
            )
            self.assertEqual(vag.check_max_new_fn_lines(root, {}), [])

            # New 157-line prod fn -> must FAIL
            _write(
                root,
                "rust/cadpeek_rs/src/too_long.rs",
                f"pub fn monster_fn() -> i32 {{\n    let mut x = 0;\n{body_155}\n    x\n}}\n",
            )
            errs = vag.check_max_new_fn_lines(root, {})
            self.assertEqual(len(errs), 1)
            self.assertIn("[P2-MAX-NEW-FN-LINES]", errs[0])
            self.assertIn("monster_fn", errs[0])

            # Legacy fn allowed within +10 slack, fails beyond +10
            legacy = {("rust/cadpeek_rs/src/too_long.rs", "monster_fn"): 150}
            self.assertEqual(vag.check_max_new_fn_lines(root, legacy), [])
            legacy_tight = {("rust/cadpeek_rs/src/too_long.rs", "monster_fn"): 145}
            errs_grow = vag.check_max_new_fn_lines(root, legacy_tight)
            self.assertEqual(len(errs_grow), 1)
            self.assertIn("[P2-MAX-NEW-FN-LINES]", errs_grow[0])

    def test_p2_string_error_count_reads_the_whole_type(self) -> None:
        for blob, expected in [
            ("fn a() -> Result<(), String> {}", 1),
            ("fn a() -> Result<Vec<(String, PathBuf)>, std::string::String> {}", 1),
            ("fn a() -> Result<\n    HashMap<String, String>,\n    String,\n> {}", 1),
            ("fn a(f: impl Fn() -> Result<Box<dyn Fn(u8) -> [f64; 2]>, String>) {}", 1),
            ("type R = Option<Result<Result<u8, String>, String>>;", 2),
            ("type Result<T, E = String> = std::result::Result<T, E>;", 1),
            ("fn a() { Result::<u8, String>::Ok(1) }", 1),
            ("fn a() -> Result<HashMap<String, String>, CadError> {}", 0),
            ('const HELP: &str = "returns Result<T, String>";', 0),
            ("fn a() -> Result<String, &'static str> {}", 0),
            ("fn a() -> io::Result<String> {}", 0),
            ("fn a() -> fmt::Result { let m: HashMap<u8, String> = f(); }", 0),
            ("fn a() -> Result<u8, StringError> {}", 0),
        ]:
            self.assertEqual(vag.count_string_errors(blob), expected, blob)

    def test_p2_string_error_budget_only_goes_down(self) -> None:
        rel = "rust/cadpeek_rs/src/legacy.rs"
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(
                root,
                rel,
                "// fn old() -> Result<(), String>\n"
                "pub fn a() -> Result<(), String> { Ok(()) }\n"
                "pub fn b() -> Result<(), String> { Ok(()) }\n"
                "#[cfg(test)]\n"
                "mod tests { fn t() -> Result<(), String> { Ok(()) } }\n",
            )
            self.assertEqual(vag.check_string_error_budget(root, {rel: 2}), [])
            errs = vag.check_string_error_budget(root, {rel: 1})
            self.assertEqual(len(errs), 1)
            self.assertIn("[P2-STRING-ERROR-BUDGET-RATCHET]", errs[0])
            self.assertEqual(len(vag.check_string_error_budget(root, {})), 1)

            notices: list[str] = []
            self.assertEqual(vag.check_string_error_budget(root, {rel: 3}, notices), [])
            self.assertEqual(len(notices), 1)
            self.assertIn("is now 2 (was 3); lower the allowlist", notices[0])

    def test_p2_map_err_to_string_erasure_ratchet(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            rel = "rust/cadpeek_rs/src/erase.rs"
            _write(
                root,
                rel,
                "pub fn f(r: Result<(), i32>) -> Result<(), String> {\n"
                "    r.map_err(|e| e.to_string())?;\n"
                "    r.map_err(|err| err.to_string())\n"
                "}\n"
                "pub fn ok(r: Result<(), i32>) -> Result<(), String> {\n"
                "    r.map_err(|e| format!(\"ctx: {e}\"))\n"
                "}\n"
                "#[cfg(test)]\n"
                "mod tests { fn t(r: Result<(), i32>) { let _ = r.map_err(|e| e.to_string()); } }\n",
            )
            self.assertEqual(vag.check_no_new_map_err_to_string(root, {rel: 2}), [])
            errs = vag.check_no_new_map_err_to_string(root, {rel: 1})
            self.assertEqual(len(errs), 2, errs)
            self.assertIn("[P2-MAP-ERR-STRING-ERASURE-RATCHET]", errs[0])
            self.assertIn("total 2 > 1", errs[1])
            self.assertEqual(len(vag.check_no_new_map_err_to_string(root, {})), 2)

            notices: list[str] = []
            self.assertEqual(vag.check_no_new_map_err_to_string(root, {rel: 3}, notices), [])
            self.assertEqual(len(notices), 1)
            self.assertIn("is now 2 (was 3); lower the allowlist", notices[0])

            # Submodule split (`batch.rs` -> `batch/dispatch.rs`) passes when module total holds.
            batch = "rust/cadpeek_rs/src/drawing/batch.rs"
            dispatch = "rust/cadpeek_rs/src/drawing/batch/dispatch.rs"
            _write(root, batch, "pub fn a(r: Result<(), i32>) -> Result<(), String> { r.map_err(|e| e.to_string()) }\n")
            _write(root, dispatch, "pub fn b(r: Result<(), i32>) -> Result<(), String> { r.map_err(|e| e.to_string()) }\n")
            self.assertEqual(vag.check_no_new_map_err_to_string(root, {rel: 2, batch: 2}), [])
            # Adding a second erasure in the split submodule exceeds the module cap.
            _write(
                root,
                dispatch,
                "pub fn b(r: Result<(), i32>) -> Result<(), String> { r.map_err(|e| e.to_string())?; r.map_err(|e| e.to_string()) }\n",
            )
            self.assertEqual(len(vag.check_no_new_map_err_to_string(root, {rel: 2, batch: 2})), 2)
            # An unrelated sibling file is still rejected at limit 0.
            _write(root, dispatch, "pub fn b(r: Result<(), i32>) -> Result<(), String> { r.map_err(|e| e.to_string()) }\n")
            _write(root, "rust/cadpeek_rs/src/drawing/other.rs", "pub fn c(r: Result<(), i32>) -> Result<(), String> { r.map_err(|e| e.to_string()) }\n")
            errs = vag.check_no_new_map_err_to_string(root, {rel: 2, batch: 2})
            self.assertTrue(any("other.rs" in e for e in errs), errs)

    def test_p2_overlay_ogc_only(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            rel = "rust/crates/cad-scene-ir/src/scene_ir/overlay_ops.rs"
            _write(
                root,
                rel,
                "pub fn ok() { let _ = FloatOverlay::<[f64; 2], i32>::new_empty(OverlayOptions::ogc(), s, 0); }\n"
                "#[cfg(test)]\nmod tests { fn t() { let _ = FloatOverlay::new_empty(Default::default(), s, 0); } }\n",
            )
            self.assertEqual(vag.check_overlay_ogc_only(root, {}), [])
            _write(root, rel, "pub fn bad() { let _ = FloatOverlay::<[f64; 2], i32>::new_empty(Default::default(), s, 0); }\n")
            errs = vag.check_overlay_ogc_only(root, {})
            self.assertEqual(len(errs), 1)
            self.assertIn("[P2-OVERLAY-OGC-ONLY]", errs[0])
            _write(root, rel, "pub fn bad2() { let _ = FloatOverlay::new_empty(i_overlay::float::overlay::OverlayOptions::default(), s, 0); }\n")
            self.assertEqual(len(vag.check_overlay_ogc_only(root, {})), 1)

    def test_p2_kernel_no_shadow_solver(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "rust/crates/cad-kernel/src/geom.rs", "pub fn orient2d_ok() {}\n")
            self.assertEqual(vag.check_kernel_no_shadow_solver(root), [])
            _write(
                root,
                "rust/crates/cad-kernel/src/even_odd.rs",
                "pub fn even_odd_area() -> f64 { 0.0 }\n"
                "#[cfg(test)]\nmod tests { fn slab_bounds() {} }\n",
            )
            errs = vag.check_kernel_no_shadow_solver(root)
            self.assertEqual(len(errs), 1)
            self.assertIn("[P2-KERNEL-NO-SHADOW-SOLVER]", errs[0])
            self.assertIn("even_odd_area", errs[0])

    def test_p2_error_classify_guesses_only_go_down(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            self.assertEqual(vag.check_error_classify_guesses(root, {}), [])
            _write(
                root,
                vag.ERROR_CLASSIFY_FILE,
                'pub fn guess(m: &str) -> bool { m.starts_with("A:") || m.contains("b") }\n'
                'pub fn unit(x: f64) -> bool { (0.0..=1.0).contains(&x) }\n'
                '#[cfg(test)]\nmod tests { fn t() { assert!("x".contains("x")); } }\n',
            )
            self.assertEqual(vag.check_error_classify_guesses(root, {vag.ERROR_CLASSIFY_FILE: 2}), [])
            errs = vag.check_error_classify_guesses(root, {vag.ERROR_CLASSIFY_FILE: 1})
            self.assertEqual(len(errs), 1)
            self.assertIn("[P2-ERROR-CLASSIFY-GUESS-RATCHET]", errs[0])

    def test_p2_no_new_score_magic(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write(root, "rust/cadpeek_rs/src/ok.rs", "pub fn tier() -> u8 { 1 }\n")
            self.assertEqual(vag.check_no_new_score_magic(root, {}), [])

            _write(
                root,
                "rust/cadpeek_rs/src/bad.rs",
                "pub fn guess() -> f64 { let mut score = 0.0; score += 0.35; score }\n",
            )
            errs = vag.check_no_new_score_magic(root, {})
            self.assertEqual(len(errs), 1)
            self.assertIn("[P2-NO-NEW-SCORE-MAGIC]", errs[0])

    def test_p2_public_repo_hygiene(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            # Generic placeholders must PASS
            _write(
                root,
                "docs/clean.md",
                "CI runs under /home/runner/work and test fixture /home/u/fonts/a.ttf.\n",
            )
            self.assertEqual(vag.check_public_repo_hygiene(root), [])

            # Personal home paths & GPL header must FAIL (constructed via concatenation so this test file stays clean)
            _write(root, "docs/leak_linux.md", "path = " + "/ho" + "me/alice/secret.dwg\n")
            _write(root, "rust/cadpeek_rs/src/leak_mac.rs", "// " + "/Us" + "ers/bob/proj/a.dxf\n")
            _write(root, "scripts/leak_win.py", 'P = r"' + "C:\\Us" + 'ers\\devname\\a.dwg"\n')
            _write(root, "rust/crates/cad-new/src/gpl.rs", "// " + "GNU General " + "Public License v3\n")
            errs = vag.check_public_repo_hygiene(root)
            self.assertEqual(len(errs), 4)
            self.assertTrue(all("[P2-PUBLIC-REPO-HYGIENE]" in e for e in errs))

    def test_p2_public_repo_hygiene_truncated_tool_output(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            # Ordinary prose about truncation / output ids must PASS
            _write(root, "rust/cadpeek_rs/src/ok.rs", "// output truncated; see output_id in the log\nfn f() {}\n")
            _write(root, "docs/ok.md", "Large output is saved under an output_id.\n")
            self.assertEqual(vag.check_public_repo_hygiene(root), [])

            # A spill marker pasted into source must FAIL with its exact line (marker built by concatenation)
            marker = "...[trunc" + "ated; full output saved as output_" + "id=out_981375c5efed (6397 lines)]..."
            _write(root, "rust/plugins/domains/cut.rs", "fn a() {\n    max_clips_per\n" + marker + "\n}\n")
            _write(root, "scripts/cut.py", "x = 1  " + marker + "\n")
            errs = vag.check_public_repo_hygiene(root)
            self.assertEqual(len(errs), 2, errs)
            self.assertIn("rust/plugins/domains/cut.rs:3 ", errs[0])
            self.assertIn("scripts/cut.py:1 ", errs[1])
            self.assertTrue(all("[P2-PUBLIC-REPO-HYGIENE]" in e and "truncated tool-output marker" in e for e in errs))


def _governance(rows: str) -> str:
    return (
        "# Governance\n\n<!-- governance-roster:begin -->\n"
        "| GitHub | 角色 | 负责目录 | 备注 |\n|---|---|---|---|\n"
        f"{rows}<!-- governance-roster:end -->\n"
    )


class TestGovernanceGateP2(unittest.TestCase):
    """#1215: GOVERNANCE.md roster and .github/CODEOWNERS must stay in lockstep."""

    def _repo(self, root: Path, rows: str, codeowners: str) -> None:
        for d in ("rust", "docs", ".github/workflows"):
            (root / d).mkdir(parents=True, exist_ok=True)
        _write(root, "GOVERNANCE.md", _governance(rows))
        _write(root, ".github/CODEOWNERS", codeowners)

    def test_consistent_roster_passes_and_meets_bus_factor(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            self._repo(
                root,
                "| @Owner | `owner` | 全仓 | |\n| @alice | `reviewer` | rust | |\n"
                "| @bob | `maintainer` | docs | |\n| @carol | `releaser` | ci | |\n",
                "# comment\n* @owner\n/rust/ @owner @Alice  # trailing comment\n"
                "/docs/**/*.md @bob\n/.github/ @owner @carol\n",
            )
            notices: list[str] = []
            self.assertEqual(vag.check_governance(root, notices=notices), [])
            self.assertEqual(notices, [])

    def test_owner_only_roster_passes_with_bus_factor_notice(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            self._repo(root, "| @owner | `owner` | 全仓 | |\n", "* @owner\n/rust/ @owner\n")
            notices: list[str] = []
            self.assertEqual(vag.check_governance(root, notices=notices), [])
            self.assertEqual(len(notices), 1)
            self.assertIn("0 non-owner reviewer(s)", notices[0])
            self.assertIn("0 non-owner releaser(s)", notices[0])

    def test_codeowners_drift_fails(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            self._repo(
                root,
                "| @owner | `owner` | 全仓 | |\n| @alice | `reviewer` | rust | |\n| @dave | `contributor` | | |\n",
                "* @owner\n"
                "/rust/ @ghost\n"  # not in roster
                "/docs/ @dave\n"  # contributor cannot be a required reviewer
                "/.github/ @alice\n"  # reviewer cannot own release paths
                "/removed_dir/ @owner\n"  # stale anchored path
                "/legacy/*.py @owner\n",  # globs are not existence-checked
            )
            errs = vag.check_governance(root)
            self.assertEqual(len(errs), 4, errs)
            self.assertTrue(all(e.startswith("[P2-GOVERNANCE]") for e in errs))
            joined = "\n".join(errs)
            for needle in ("`@ghost` is not registered", "`@dave` has role `contributor`",
                           "release path `/.github/`", "`/removed_dir/` matches no path"):
                self.assertIn(needle, joined)

    def test_malformed_roster_fails(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            self._repo(
                root,
                "| @owner | `owner` | | |\n| @owner | `reviewer` | | |\n"
                "| @bad_handle! | `reviewer` | | |\n| @erin | `boss` | | |\n",
                "* @owner\n",
            )
            errs = vag.check_governance(root)
            self.assertEqual(len(errs), 3, errs)
            joined = "\n".join(errs)
            self.assertIn("more than once", joined)
            self.assertIn("malformed GitHub handle", joined)
            self.assertIn("role `boss`", joined)

            _write(root, "GOVERNANCE.md", "| @owner | `owner` | | |\n")  # markers missing
            self.assertIn("markers", vag.check_governance(root)[0])

            _write(root, "GOVERNANCE.md", _governance("| @alice | `reviewer` | | |\n"))
            self.assertIn("at least one `owner`", "\n".join(vag.check_governance(root)))

    def test_missing_files_fail(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            self.assertIn("GOVERNANCE.md does not exist", vag.check_governance(root)[0])
            _write(root, "GOVERNANCE.md", _governance("| @owner | `owner` | | |\n"))
            self.assertIn(".github/CODEOWNERS does not exist", vag.check_governance(root)[0])

    def test_live_repository_is_consistent(self) -> None:
        self.assertEqual(vag.check_governance(REPO_ROOT), [])

    def test_p2_anti_drift_ratchets(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            # Definitions (incl. multiline/whitespace), comments, and strings must not match.
            _write(
                root,
                "rust/crates/cad-scene-ir/src/geometry_core.rs",
                "// entity_bbox_rotated_indexed(comment)\n"
                "let _s = \"entity_bbox_rotated_indexed(str)\";\n"
                "pub fn\n    entity_bbox_rotated_indexed() {}\n",
            )
            _write(
                root,
                "rust/crates/cad-kernel/src/request_ctx.rs",
                "// set_allow_external_xrefs(true)\n"
                "let _s = \"set_allow_external_xrefs(true)\";\n"
                "pub fn  set_allow_external_xrefs(allow: bool) { let _ = allow; }\n",
            )
            _write(
                root,
                "rust/crates/cad-scene-ir/src/scale_consensus.rs",
                "pub fn infer_sheet_scale() {}\nlet std_scales = [1.0];\n",
            )
            self.assertEqual(vag.check_no_new_unlayered_bbox(root, {}), [])
            self.assertEqual(vag.check_no_new_global_xref(root, {}), [])
            self.assertEqual(vag.check_no_new_scale_heuristic(root, {}), [])

            _write(
                root,
                "rust/cadpeek_rs/src/drift.rs",
                "fn f() {\n"
                "    let _ = entity_bbox_rotated_indexed(a);\n"
                "    set_allow_external_xrefs(true);\n"
                "}\n"
                "fn infer_custom_scale() {}\n"
                "const std_scales: [f64; 1] = [1.0];\n"
                "static std_scales: [f64; 1] = [1.0];\n"
                "fn g() { let mut std_scales = [1.0, 2.0]; let _ = std_scales; }\n",
            )
            self.assertIn(
                "[P2-NO-NEW-UNLAYERED-BBOX]",
                "\n".join(vag.check_no_new_unlayered_bbox(root, {})),
            )
            self.assertIn(
                "[P2-NO-NEW-GLOBAL-XREF]",
                "\n".join(vag.check_no_new_global_xref(root, {})),
            )
            scale_errs = "\n".join(vag.check_no_new_scale_heuristic(root, {}))
            self.assertIn("[P2-NO-NEW-SCALE-HEURISTIC]", scale_errs)
            self.assertIn("4 > 0", scale_errs)

            # Live repo must pass with 0 violations.
            self.assertEqual(vag.check_no_new_unlayered_bbox(REPO_ROOT), [])
            self.assertEqual(vag.check_no_new_global_xref(REPO_ROOT), [])
            self.assertEqual(vag.check_no_new_scale_heuristic(REPO_ROOT), [])


if __name__ == "__main__":
    unittest.main()
