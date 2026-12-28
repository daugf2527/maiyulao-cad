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
        }
        for src, expected in cases.items():
            with self.subTest(src=src):
                self.assertIn(expected, _paths(src))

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
