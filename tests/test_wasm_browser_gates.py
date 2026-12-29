"""Tests for the browser (WASM) guards from #783.

* ``[P2-WASM-PORTABLE-VM]`` in ``scripts/ci/verify_architecture_gates.py``
* the first-load size budget in ``scripts/ci/verify_wasm_budget.py``

Pure stdlib; runs with ``python3 -m unittest tests/test_wasm_browser_gates.py``.
"""
from __future__ import annotations

import gzip
import importlib.util
import os
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]


def _load(name: str, rel: str):
    spec = importlib.util.spec_from_file_location(name, REPO_ROOT / rel)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    spec.loader.exec_module(mod)
    return mod


vag = _load("verify_architecture_gates", "scripts/ci/verify_architecture_gates.py")
vwb = _load("verify_wasm_budget", "scripts/ci/verify_wasm_budget.py")


def _paths(src: str) -> list[str]:
    return [path for _, path, _ in vag.find_wasm_unsupported_uses(src)]


class TestUseTreeExpansion(unittest.TestCase):
    def test_nested_groups_aliases_self_and_glob(self) -> None:
        self.assertEqual(
            vag.expand_use_tree("std::{time::{self as t, Instant}, fs, io::Cursor}"),
            [
                ("std::time", "t"),
                ("std::time::Instant", "Instant"),
                ("std::fs", "fs"),
                ("std::io::Cursor", "Cursor"),
            ],
        )
        self.assertEqual(vag.expand_use_tree("::rayon::prelude::*"), [("rayon::prelude", "*")])
        self.assertEqual(
            vag.expand_use_tree("std::time::{\n    Duration,\n    Instant as Clock,\n}"),
            [("std::time::Duration", "Duration"), ("std::time::Instant", "Clock")],
        )


class TestWasmPortableVmDetection(unittest.TestCase):
    def test_flags_each_runtime_trap(self) -> None:
        cases = {
            "use std::time::Instant;\n": "std::time::Instant",
            "use std::time::{Duration, SystemTime};\n": "std::time::SystemTime",
            "use std::{fs, io};\n": "std::fs",
            "fn f() { let t = std::time::Instant::now(); }\n": "std::time::Instant",
            "fn f() { ::std::thread::spawn(|| ()); }\n": "std::thread",
            "use std::time;\nfn f() { let _ = time::Instant::now(); }\n": "std::time::Instant",
            "use std::time as t;\nfn f() { let _ = t::SystemTime::now(); }\n": "std::time::SystemTime",
            "use rayon::prelude::*;\n": "rayon",
            "fn f() { std::process::exit(1) }\n": "std::process",
            "fn f() { let _ = std::net::TcpStream::connect(\"x\"); }\n": "std::net",
            # Glob imports: the glob path itself is portable, the names it binds are not.
            "use std::time::*;\nfn f() { let _ = Instant::now(); }\n": "std::time::Instant",
            "use std::time::*;\nfn f() { let _ = SystemTime::now(); }\n": "std::time::SystemTime",
            "use std::time::*;\nfn f() -> u64 { UNIX_EPOCH.elapsed().unwrap().as_secs() }\n": "std::time::UNIX_EPOCH",
            "use std::*;\nfn f() { thread::spawn(|| ()); }\n": "std::thread",
            "use std::*;\nfn f() { let _ = time::Instant::now(); }\n": "std::time::Instant",
            "use std::*;\nfn f() { let _ = fs::read(\"a\"); }\n": "std::fs",
            "use std::*;\nfn f() { process::exit(1) }\n": "std::process",
            "use std::*;\nfn f() { let _ = net::TcpStream::connect(\"x\"); }\n": "std::net",
            "use ::std::{io, *};\nfn f() { thread::sleep(Default::default()); }\n": "std::thread",
            "use std::{time::{self, *}};\nfn f() { let _ = Instant::now(); }\n": "std::time::Instant",
            "use std::time as t;\nuse t::*;\nfn f() { let _ = Instant::now(); }\n": "std::time::Instant",
            "use std::*;\nuse time::*;\nfn f() { let _ = SystemTime::now(); }\n": "std::time::SystemTime",
            "use std::thread::*;\nfn f() { spawn(|| ()); }\n": "std::thread",
            # A `use` rooted at an alias, even one declared after it, and multi-segment alias paths.
            "use t::Instant;\nuse std::time as t;\n": "std::time::Instant",
            "use std as s;\nfn f() { let _ = s::fs::read(\"a\"); }\n": "std::fs",
            "use std as s;\nfn f() { let _ = s :: time :: Instant :: now(); }\n": "std::time::Instant",
            # Char/byte literals and raw strings must not hide the rest of the line.
            "fn f() { let q = '\"'; let _ = std::fs::read(\"a\"); }\n": "std::fs",
            "fn f() { let q = b'\"'; let _ = std::fs::read(\"a\"); }\n": "std::fs",
            "fn f() { let q = '\\''; let _ = std::fs::read(\"a\"); }\n": "std::fs",
            "fn f() { let q = '\\u{22}'; std::process::exit(0) }\n": "std::process",
            "fn f() { let q = '\\x22'; std::process::exit(0) }\n": "std::process",
            "fn f() { let s = r#\"\" // \"#; std::thread::yield_now(); }\n": "std::thread",
            "fn f<'a>(x: &'a str) -> &'a str { std::process::abort() }\n": "std::process",
        }
        for src, expected in cases.items():
            with self.subTest(src=src):
                self.assertIn(expected, _paths(src))

    def test_glob_reports_each_use_site_not_the_portable_import(self) -> None:
        src = "use std::time::*;\nfn f() -> Duration {\n    let a = Instant::now();\n    let b: Instant = a;\n    b.elapsed()\n}\n"
        self.assertEqual(
            [(ln, p) for ln, p, _ in vag.find_wasm_unsupported_uses(src)],
            [(3, "std::time::Instant"), (4, "std::time::Instant")],
        )

    def test_code_off_on_wasm_is_skipped_but_uncertain_cfg_is_scanned(self) -> None:
        skipped = {
            "same-line cfg(test) module": "#[cfg(test)] mod t { use std::fs; }\n",
            "same-line #[test] fn": "#[test] fn t() { std::fs::read(\"a\").ok(); }\n",
            "tokio::test": "#[tokio::test]\nasync fn t() { std::thread::spawn(|| ()); }\n",
            "cfg(test) use": "#[cfg(test)]\nuse std::time::Instant;\n",
            "host-only fn": "#[cfg(not(target_arch = \"wasm32\"))]\nfn host() { std::fs::read(\"a\").ok(); }\n",
            "host-only family": "#[cfg(not(target_family = \"wasm\"))]\nuse std::time::Instant;\n",
            "windows": "#[cfg(windows)]\nfn w() { std::process::exit(0) }\n",
            "all(unix, feature)": "#[cfg(all(unix, feature = \"x\"))]\nfn u() { std::fs::read(\"a\").ok(); }\n",
            "any(test, linux)": "#[cfg(any(test, target_os = \"linux\"))]\nfn u() { std::fs::read(\"a\").ok(); }\n",
            "stacked attributes": "#[cfg(test)]\n#[allow(dead_code)]\n#[inline]\nfn t() { std::fs::read(\"a\").ok(); }\n",
            "statement in fn": "fn f() {\n    #[cfg(not(target_arch = \"wasm32\"))]\n    let _ = std::fs::read(\"a\");\n}\n",
            "file-level inner cfg": "#![cfg(not(target_arch = \"wasm32\"))]\nuse std::fs;\nfn f() { std::process::exit(0) }\n",
            "nested block comment": "/* a /* b */ std::fs::read() */ fn f() {}\n",
            "raw string": "fn f() { let s = r##\"std::fs::read(\"#\") \"##; }\n",
            "line comment": "fn f() {} // use std::fs;\n",
            "string with comment marker": "fn f() { let s = \"// \\\" std::fs::read\"; }\n",
        }
        for label, src in skipped.items():
            with self.subTest(label=label):
                self.assertEqual(_paths(src), [])
        scanned = {
            "wasm-only cfg": "#[cfg(target_arch = \"wasm32\")]\nfn w() { std::fs::read(\"a\").ok(); }\n",
            "feature cfg": "#[cfg(feature = \"x\")]\nfn w() { std::fs::read(\"a\").ok(); }\n",
            "not(test)": "#[cfg(not(test))]\nfn w() { std::fs::read(\"a\").ok(); }\n",
            "any(test, feature)": "#[cfg(any(test, feature = \"x\"))]\nfn w() { std::fs::read(\"a\").ok(); }\n",
            "malformed cfg": "#[cfg(not(test, feature))]\nfn w() { std::fs::read(\"a\").ok(); }\n",
            "cfg_attr is not cfg": "#[cfg_attr(test, allow(dead_code))]\nfn w() { std::fs::read(\"a\").ok(); }\n",
            "inner cfg inside a module": "mod m {\n    #![cfg(test)]\n}\nfn w() { std::fs::read(\"a\").ok(); }\n",
        }
        for label, src in scanned.items():
            with self.subTest(label=label):
                self.assertIn("std::fs", _paths(src))

    def test_skipped_item_never_swallows_the_next_one(self) -> None:
        cases = {
            "generic commas": "#[test] fn t<A, B: Into<Vec<u8>>>() {}\nfn f() { std::fs::read(\"a\").ok(); }\n",
            "brace char in test module": "#[cfg(test)]\nmod t {\n    fn g() -> char { '{' }\n}\nfn f() { std::fs::read(\"a\").ok(); }\n",
            "closing brace char": "#[cfg(test)]\nmod t { fn g() -> char { '}' } }\nfn f() { std::fs::read(\"a\").ok(); }\n",
            "array type semicolon": "#[cfg(test)]\nconst C: [u8; 2] = [1, 2];\nfn f() { std::fs::read(\"a\").ok(); }\n",
            "struct field": "struct S {\n    #[cfg(test)]\n    a: Vec<u8>,\n    b: std::fs::File,\n}\n",
            "match arm": "fn f(x: u8) {\n    match x {\n        #[cfg(test)]\n        0 => {}\n        _ => { std::fs::read(\"a\").ok(); }\n    }\n}\n",
        }
        for label, src in cases.items():
            with self.subTest(label=label):
                self.assertIn("std::fs", _paths(src))

    def test_extreme_scales_and_nesting(self) -> None:
        self.assertEqual(vag.find_wasm_unsupported_uses(""), [])
        self.assertEqual(vag.find_wasm_unsupported_uses("\n" * 5), [])
        # A 20k-line file: the one trap on the last line is reported at its exact line.
        big = "fn f() { let _ = 1 + 2; }\n" * 20_000 + "fn g() { std::thread::yield_now(); }\n"
        self.assertEqual([(ln, p) for ln, p, _ in vag.find_wasm_unsupported_uses(big)], [(20_001, "std::thread")])
        # 200 nested modules: a test module at the bottom is skipped, production code after it is not.
        depth = 200
        nested = "mod m {\n" * depth + "#[cfg(test)] mod t { use std::fs; }\nfn p() { std::process::exit(0) }\n" + "}\n" * depth
        self.assertEqual(_paths(nested), ["std::process"])
        # A deeply nested use tree still binds the leaf name.
        tree = "use std::" + "{" * 50 + "time::Instant" + "}" * 50 + ";\n"
        self.assertEqual(_paths(tree), ["std::time::Instant"])
        # A long run of literals and nested comments keeps line numbers exact.
        noisy = "/* /* */ */ let a = '\"'; let b = \"'\"; let c = r#\"\"\"#;\n" * 1000 + "fn z() { std::fs::read(\"a\").ok(); }\n"
        self.assertEqual([ln for ln, _, _ in vag.find_wasm_unsupported_uses(noisy)], [1001])

    def test_mask_keeps_offsets_and_line_breaks(self) -> None:
        src = "let a = '\"'; /* x\n /* y */ \n */ let s = r#\"a\nb\"#; // c\nlet l: &'static str = \"q\";\n"
        masked = vag.mask_rust_source(src)
        self.assertEqual(len(masked), len(src))
        self.assertEqual([i for i, c in enumerate(masked) if c == "\n"], [i for i, c in enumerate(src) if c == "\n"])
        self.assertNotIn('"', masked)
        self.assertNotIn("/*", masked)
        self.assertIn("&'static str", masked)

    def test_reports_the_source_line(self) -> None:
        src = "// header\n\nuse web_time::Duration;\nfn f() {\n    let _ = std::time::Instant::now();\n}\n"
        self.assertEqual([(ln, p) for ln, p, _ in vag.find_wasm_unsupported_uses(src)], [(5, "std::time::Instant")])

    def test_portable_code_is_not_flagged(self) -> None:
        src = (
            "use web_time::Instant;\n"
            "use std::time::Duration;\n"
            "use std::io::Cursor;\n"
            "use std::collections::BTreeMap;\n"
            "use std::{rc::Rc, cell::RefCell};\n"
            "thread_local! { static X: u8 = 0; }\n"
            "fn f() -> u64 {\n"
            "    let start = Instant::now();\n"
            "    let _ = std::thread_local_like();\n"
            "    let msg = \"std::fs::read is not allowed\";\n"
            "    // std::time::Instant::now() in a comment\n"
            "    start.elapsed().as_micros() as u64\n"
            "}\n"
            "#[cfg(test)]\n"
            "mod tests {\n"
            "    use std::time::Instant;\n"
            "    #[test] fn t() { let _ = std::fs::read(\"a\"); }\n"
            "}\n"
        )
        self.assertEqual(vag.find_wasm_unsupported_uses(src), [])

    def test_unrelated_module_named_like_std_is_not_followed(self) -> None:
        src = "mod time { pub struct Instant; }\nfn f() { let _ = time::Instant; }\n"
        self.assertEqual(_paths(src), [])

    def test_explicit_imports_and_local_items_shadow_globs(self) -> None:
        cases = [
            "use web_time::Instant;\nuse std::time::*;\nfn f() { let _ = Instant::now(); let _ = Duration::ZERO; }\n",
            "use std::time::*;\nfn f() -> Duration { Duration::from_millis(1) }\n",
            "use std::*;\nmod time { pub struct Instant; }\nfn f() { let _ = time::Instant; }\n",
            "use web_time as time;\nuse std::*;\nfn f() { let _ = time::Instant::now(); }\n",
            "use std::time::*;\nstruct Instant;\nfn f() { let _ = Instant; }\n",
            "use std::*;\nfn f(thread: u8) -> u8 { thread }\n",
            "use std::*;\nfn f() { let _ = collections::BTreeMap::<u8, u8>::new(); }\n",
            "use std::time::*;\nfn f(x: web_time::Instant) { let _ = x.Instant; }\n",
        ]
        for src in cases:
            with self.subTest(src=src):
                self.assertEqual(_paths(src), [])
        # Shadowing one glob name leaves the others bound.
        self.assertEqual(
            _paths("use web_time::Instant;\nuse std::time::*;\nfn f() { let _ = SystemTime::now(); }\n"),
            ["std::time::SystemTime"],
        )


class TestCfgEvaluationOnWasm(unittest.TestCase):
    def test_truth_table(self) -> None:
        table = {
            "test": False,
            "not(test)": True,
            'target_arch = "wasm32"': True,
            'target_arch = "x86_64"': False,
            'not(target_arch = "wasm32")': False,
            'target_family = "wasm"': True,
            'target_os = "unknown"': True,
            'target_os = "linux"': False,
            "unix": False,
            "windows": False,
            'all(target_arch = "wasm32", target_os = "unknown")': True,
            'all(target_arch = "wasm32", feature = "x")': None,
            'all(unix, feature = "x")': False,
            'any(test, all(target_arch = "wasm32", target_os = "unknown"))': True,
            'any(test, feature = "x")': None,
            'not(any(test, feature = "x"))': None,
            "all()": True,
            "any()": False,
            'feature = "x"': None,
            "debug_assertions": None,
            "": None,
            "not(test, unix)": None,
            "all(test": None,
            'target_arch "wasm32"': None,
            "test test": None,
        }
        for expr, expected in table.items():
            with self.subTest(expr=expr):
                self.assertIs(vag.eval_cfg_on_wasm(expr), expected)

    def test_deeply_nested_predicate(self) -> None:
        self.assertIs(vag.eval_cfg_on_wasm("not(" * 101 + "test" + ")" * 101), True)
        self.assertIs(vag.eval_cfg_on_wasm("not(" * 100 + "test" + ")" * 100), False)


class TestSharedLineHelpersUnderstandCharLiterals(unittest.TestCase):
    def test_strip_line_comment_keeps_string_after_quote_char(self) -> None:
        line = "let q = '\"'; let s = \"//x\"; // trailing"
        self.assertEqual(vag._strip_line_comment(line).rstrip(), "let q = '\"'; let s = \"//x\";")

    def test_brace_char_in_test_module_does_not_hide_production_code(self) -> None:
        src = "#[cfg(test)]\nmod t {\n    fn g() -> char { '{' }\n}\nfn prod() {}\n"
        self.assertEqual([code.strip() for _, code in vag.strip_tests_and_comments(src)], ["fn prod() {}"])


class TestWasmPortableVmGate(unittest.TestCase):
    def _repo(self, td: str, files: dict[str, str]) -> Path:
        root = Path(td)
        for rel, content in files.items():
            p = root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content, encoding="utf-8")
        return root

    def test_current_tree_passes(self) -> None:
        self.assertEqual(vag.check_wasm_portable_vm(REPO_ROOT), [])

    def test_reverting_preflight_to_std_clock_fails(self) -> None:
        """Re-introduce the exact #823 trap into a copy of the real preflight module."""
        real = (REPO_ROOT / "rust/crates/cad-vm/src/preflight.rs").read_text(encoding="utf-8")
        self.assertIn("use web_time::Instant;", real)
        with tempfile.TemporaryDirectory() as td:
            root = self._repo(
                td,
                {"rust/crates/cad-vm/src/preflight.rs": real.replace("use web_time::Instant;", "use std::time::Instant;")},
            )
            errors = vag.check_wasm_portable_vm(root)
        # Both the import and the call site that would trap are reported.
        import_ln = real.splitlines().index("use web_time::Instant;") + 1
        call_ln = next(i for i, l in enumerate(real.splitlines(), 1) if "Instant::now()" in l)
        self.assertEqual(
            [e.split(" uses ")[0] for e in errors],
            [
                f"[P2-WASM-PORTABLE-VM] rust/crates/cad-vm/src/preflight.rs:{import_ln}",
                f"[P2-WASM-PORTABLE-VM] rust/crates/cad-vm/src/preflight.rs:{call_ln}",
            ],
        )
        self.assertTrue(all("use `web_time::Instant`" in e for e in errors), errors)

    def test_probe_example_is_scanned_and_other_crates_are_not(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = self._repo(
                td,
                {
                    "rust/crates/cad-vm/examples/wasm_probe/browser.rs": "use std::fs::read;\n",
                    "rust/crates/cad-runtime/src/lib.rs": "use std::time::Instant;\n",
                },
            )
            errors = vag.check_wasm_portable_vm(root)
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("wasm_probe/browser.rs:1 uses `std::fs`", errors[0])

    def test_gate_is_wired_into_p2(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = self._repo(td, {"rust/crates/cad-vm/src/lib.rs": "use std::thread;\n"})
            errors = vag.check_p2_standards_ratchets(root)
        self.assertTrue(any(e.startswith("[P2-WASM-PORTABLE-VM]") for e in errors), errors)


def _module(payload: bytes) -> bytes:
    # A custom section (id 0) named "x" carrying `payload` keeps the module valid.
    name = b"\x01x"
    body = name + payload
    size = len(body)
    leb = bytearray()
    while True:
        b = size & 0x7F
        size >>= 7
        leb.append(b | (0x80 if size else 0))
        if not size:
            break
    return vwb.WASM_MAGIC + vwb.WASM_VERSION_1 + b"\x00" + bytes(leb) + body


class TestWasmBudget(unittest.TestCase):
    def _write(self, td: str, data: bytes, name: str = "m.wasm") -> Path:
        p = Path(td) / name
        p.write_bytes(data)
        return p

    def test_measures_exact_gzip9_size_under_budget(self) -> None:
        data = _module(b"cad" * 1000)
        with tempfile.TemporaryDirectory() as td:
            p = self._write(td, data)
            errors, size = vwb.check(p)
            self.assertEqual(errors, [])
            self.assertEqual(size, vwb.WasmSize(len(data), len(gzip.compress(data, 9, mtime=0))))
            self.assertEqual(vwb.main([str(p)]), 0)

    def test_over_budget_fails_and_boundary_is_inclusive(self) -> None:
        data = _module(os.urandom(4096))  # incompressible
        gz = len(gzip.compress(data, 9, mtime=0))
        with tempfile.TemporaryDirectory() as td:
            p = self._write(td, data)
            self.assertEqual(vwb.check(p, gz)[0], [])
            errors, size = vwb.check(p, gz - 1)
            self.assertEqual(len(errors), 1)
            self.assertIn("first-load budget (#783)", errors[0])
            self.assertEqual(size.gzip_bytes, gz)
            self.assertEqual(vwb.main([str(p), "--max-gzip-bytes", str(gz - 1)]), 1)

    def test_default_budget_is_8_mib(self) -> None:
        self.assertEqual(vwb.MAX_FIRST_LOAD_GZIP_BYTES, 8_388_608)

    def test_non_wasm_inputs_never_pass(self) -> None:
        bad = {
            "missing": None,
            "empty": b"",
            "html error page": b"<!doctype html><title>404</title>",
            "gzip of a module": gzip.compress(_module(b"x")),
            "wrong version": vwb.WASM_MAGIC + b"\x02\x00\x00\x00\x00\x01\x01x",
            "header only": vwb.WASM_MAGIC + vwb.WASM_VERSION_1,
        }
        with tempfile.TemporaryDirectory() as td:
            for label, data in bad.items():
                with self.subTest(label=label):
                    p = Path(td) / f"{label.replace(' ', '_')}.wasm"
                    if data is not None:
                        p.write_bytes(data)
                    errors, size = vwb.check(p)
                    self.assertIsNone(size)
                    self.assertEqual(len(errors), 1)
                    self.assertIn("cannot measure", errors[0])
                    self.assertEqual(vwb.main([str(p)]), 1)

    def test_non_positive_budget_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            p = self._write(td, _module(b"x"))
            self.assertIn("budget must be positive", vwb.check(p, 0)[0][0])


if __name__ == "__main__":
    unittest.main()
