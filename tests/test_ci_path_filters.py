"""scripts/ci/verify_ci_path_filters.py 的回归测试（Refs #797）。

覆盖：真实仓库正例；去掉 PR #993 补上的任一 glob 即失败的反例；glob 子集语义的边界
（``**`` 零段/多段、``*`` 不跨 ``/``、点文件、前缀相似目录）；不支持语法失败关闭；
字面量解析的极值（``format!`` 占位符、越出仓库根、仓库根本身、未入库路径、URL、
``rust/`` 内路径）；Cargo 清单编译键与仅打包键的区分；Cargo/rustup 祖先配置文件。
只依赖标准库，可用 ``python3 -m unittest tests/test_ci_path_filters.py`` 直接运行。
"""

from __future__ import annotations

import contextlib
import io
import re
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / "scripts" / "ci"))
import verify_ci_path_filters as gate  # noqa: E402

WORKFLOW = REPO / gate.DEFAULT_WORKFLOW
PR_993_GLOBS = ("examples/**", "tests/fixtures/**", "scripts/eval/agent_ab/compiler.d.ts")


def _workflow_without(*globs: str) -> str:
    text = WORKFLOW.read_text(encoding="utf-8")
    for g in globs:
        line = re.compile(rf"^\s*- '{re.escape(g)}'\n", re.M)
        # 只删 rust 过滤块中的条目：rust 块在 python 块之前，count=1 即首个出现。
        text, n = line.subn("", text, count=1)
        assert n == 1, g
    return text


def _run_main(args: list[str]) -> tuple[int, str, str]:
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        rc = gate.main(args)
    return rc, out.getvalue(), err.getvalue()


class RealRepositoryTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.report = gate.verify(REPO, gate.DEFAULT_WORKFLOW, "rust")
        cls.inputs = {i.path for i in cls.report.inputs}

    def test_current_filter_covers_every_external_input(self):
        self.assertEqual(self.report.uncovered, [])

    def test_known_inputs_are_discovered(self):
        for path in (
            "scripts/eval/agent_ab/compiler.d.ts",  # include_str! 编入 compiler host
            "examples/drawing.md",  # include_str!
            "examples/gallery/expected.json",  # include_str!
            "examples/apartment.json",  # repo_root().join(...)
            "tests/fixtures/public_dwgs/canteen.dwg",  # CARGO_MANIFEST_DIR join
            "tests/fixtures/takeoff_bench/04_open_doorway_diagonal_room.dxf",  # 仓库根 join
        ):
            with self.subTest(path=path):
                self.assertIn(path, self.inputs)

    def test_review_boundaries_hold(self):
        # 复核结论：其余外部引用都在 rust/** 内；web/dist 未入库；readme 只影响打包。
        self.assertFalse(any(p.startswith("rust/") for p in self.inputs))
        self.assertFalse(any(p.startswith("web/") for p in self.inputs))
        self.assertNotIn("README.md", self.inputs)
        self.assertIn(("readme", "README.md"), self.report.packaging_only)

    def _uncovered_without(self, *globs: str) -> set[str]:
        patterns = gate.filter_patterns(_workflow_without(*globs), "rust")
        return {i.path for i in gate.uncovered_inputs(self.report.inputs, patterns)}

    def test_gate_rejects_the_pre_993_filter(self):
        self.assertEqual(self._uncovered_without(*PR_993_GLOBS), self.inputs)

    def test_each_pr_993_glob_is_necessary(self):
        prefixes = {
            "examples/**": "examples/",
            "tests/fixtures/**": "tests/fixtures/",
            "scripts/eval/agent_ab/compiler.d.ts": "scripts/eval/agent_ab/compiler.d.ts",
        }
        for glob, prefix in prefixes.items():
            with self.subTest(glob=glob):
                uncovered = self._uncovered_without(glob)
                self.assertTrue(uncovered)
                self.assertTrue(all(p.startswith(prefix) for p in uncovered), uncovered)

    def test_main_exit_codes(self):
        rc, out, _ = _run_main([])
        self.assertEqual(rc, 0)
        self.assertIn("OK:", out)
        with tempfile.TemporaryDirectory() as tmp:
            wf = Path(tmp) / "ci.yml"
            wf.write_text(_workflow_without("scripts/eval/agent_ab/compiler.d.ts"), encoding="utf-8")
            rc, _, err = _run_main(["--workflow", str(wf)])
            self.assertEqual(rc, 1)
            self.assertIn("scripts/eval/agent_ab/compiler.d.ts", err)
            wf.write_text(
                WORKFLOW.read_text(encoding="utf-8").replace("- 'rust/**'", "- 'rust/{a,b}/**'", 1),
                encoding="utf-8",
            )
            rc, _, err = _run_main(["--workflow", str(wf)])
            self.assertEqual(rc, 2)
            self.assertIn("unsupported glob", err)
        rc, _, err = _run_main(["--filter", "no-such-filter"])
        self.assertEqual(rc, 2)

    def test_ci_runs_this_gate_unconditionally(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        static = text.split("\n  static-gates:", 1)[1].split("\n  changes:", 1)[0]
        self.assertNotIn("if:", static)
        self.assertIn("python3 scripts/ci/verify_ci_path_filters.py", static)
        self.assertIn("python3 -m unittest tests/test_ci_path_filters.py", static)


class GlobTest(unittest.TestCase):
    CASES = [
        ("rust/**", "rust/cadpeek_rs/Cargo.toml", True),
        ("rust/**", "rust/.cargo/config.toml", True),  # dot: true
        ("rust/**", "rustacean/x.rs", False),
        ("rust/**", "x/rust/a.rs", False),
        ("examples/**", "examples/gallery/README.md", True),
        ("examples/**", "examples2/a.js", False),
        ("tests/fixtures/**", "tests/fixtures/public_dwgs/canteen.dwg", True),
        ("tests/fixtures/**", "tests/test_x.py", False),
        ("scripts/eval/agent_ab/compiler.d.ts", "scripts/eval/agent_ab/compiler.d.ts", True),
        ("scripts/eval/agent_ab/compiler.d.ts", "scripts/eval/agent_ab/compiler.d.tsx", False),
        ("scripts/eval/agent_ab/compiler.d.ts", "scripts/eval/agent_ab/compilerXd.ts", False),
        ("scripts/*.py", "scripts/a.py", True),
        ("scripts/*.py", "scripts/ci/a.py", False),
        ("a/**/b.txt", "a/b.txt", True),  # ** 匹配零段
        ("a/**/b.txt", "a/x/y/b.txt", True),
        ("a/?.txt", "a/1.txt", True),
        ("a/?.txt", "a/12.txt", False),
    ]

    def test_matching_table(self):
        for pattern, path, expected in self.CASES:
            with self.subTest(pattern=pattern, path=path):
                self.assertIs(gate.path_matches(path, [gate.glob_to_regex(pattern)]), expected)

    def test_unsupported_syntax_fails_closed(self):
        for bad in ("!rust/**", "rust/{a,b}", "rust/[ab].rs", "rust/@(a)", "/rust/**", "rust/a**", ""):
            with self.subTest(bad=bad):
                with self.assertRaises(gate.FilterError):
                    gate.glob_to_regex(bad)


class WorkflowParseTest(unittest.TestCase):
    def test_parse_and_errors(self):
        text = (
            "jobs:\n  c:\n    steps:\n      - uses: dorny/paths-filter@v4\n        with:\n"
            "          filters: |\n            rust:\n              - 'rust/**'\n"
            "              # comment\n              - \"examples/**\"\n            web:\n"
            "              - web/**\n  next:\n    runs-on: x\n"
        )
        self.assertEqual(
            gate.parse_path_filters(text), {"rust": ["rust/**", "examples/**"], "web": ["web/**"]}
        )
        with self.assertRaises(gate.FilterError):
            gate.parse_path_filters("jobs: {}\n")
        with self.assertRaises(gate.FilterError):
            gate.parse_path_filters(text.replace("            web:\n", "            rust:\n"))
        with self.assertRaises(gate.FilterError):
            gate.parse_path_filters(text.replace("- web/**", "web/** oops"))


class SyntheticTreeTest(unittest.TestCase):
    FILES = {
        "rust/a/Cargo.toml": (
            '[workspace]\nmembers = [".", "../crates/b"]\n'
            '[package]\nname = "a"\nversion = "0.1.0"\nreadme = "../../README.md"\n'
            'license-file = "../../LICENSE"\nbuild = "../../tools/build.rs"\n'
            '[dependencies]\nv = { path = "../../vendor/v" }\nb = { path = "../crates/b" }\n'
        ),
        "rust/crates/b/Cargo.toml": '[package]\nname = "b"\nversion = "0.1.0"\n',
        "rust/a/src/lib.rs": '#[path = "../../plugins/mod.rs"]\nmod plugins;\n',
        "rust/plugins/mod.rs": "",
        "rust/a/tests/t.rs": "\n".join(
            [
                'const G: &str = include_str!("../../../docs/guide.md");',
                'let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");',
                'let f = format!("../../fmt/{name}.dxf");',
                'let r = root.join("tests/data/x.json");',
                'let missing = "../../nope.txt";',
                'let root = "../..";',
                'let dist = "../../web/dist";',
                'let escape = "../../../../../../etc/passwd";',
                'let url = "https://example.com/docs/guide.md";',
                'let inside = "../src/lib.rs";',
                "// \"README.md\" without a slash is not a path",
            ]
        ),
        "README.md": "",
        "LICENSE": "",
        "docs/guide.md": "",
        "docs/other.md": "",
        "data/a.bin": "",
        "data/sub/b.bin": "",
        "fmt/one.dxf": "",
        "tests/data/x.json": "",
        "tools/build.rs": "",
        "vendor/v/Cargo.toml": "",
        "vendor/v/src/lib.rs": "",
        ".cargo/config.toml": "",
    }

    def setUp(self):
        self.tracked = gate.TrackedTree(self.FILES)
        self.report = gate.collect_external_inputs(self.tracked, self.FILES.__getitem__)
        self.inputs = {i.path for i in self.report.inputs}

    def test_resolution_rules(self):
        self.assertEqual(
            self.inputs,
            {
                "docs/guide.md",  # include_str! 相对文件目录
                "data/a.bin",  # 清单目录 join 一个目录：目录下全部受跟踪文件
                "data/sub/b.bin",
                "fmt/one.dxf",  # format! 占位符截到目录
                "tests/data/x.json",  # 仓库根相对
                "tools/build.rs",  # package.build
                "vendor/v/Cargo.toml",  # path 依赖
                "vendor/v/src/lib.rs",
                ".cargo/config.toml",  # Cargo 分层配置
            },
        )
        self.assertNotIn("docs/other.md", self.inputs)

    def test_packaging_only_keys_are_separate(self):
        self.assertEqual(
            sorted(self.report.packaging_only), [("license-file", "LICENSE"), ("readme", "README.md")]
        )
        self.assertNotIn("README.md", self.inputs)
        self.assertNotIn("LICENSE", self.inputs)

    def test_untracked_ancestor_config_is_not_an_input(self):
        files = dict(self.FILES)
        del files[".cargo/config.toml"]
        files["rust-toolchain.toml"] = ""
        report = gate.collect_external_inputs(gate.TrackedTree(files), files.__getitem__)
        paths = {i.path for i in report.inputs}
        self.assertNotIn(".cargo/config.toml", paths)
        self.assertIn("rust-toolchain.toml", paths)

    def test_verify_reports_uncovered_and_passes_when_covered(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            for rel, content in self.FILES.items():
                (repo / rel).parent.mkdir(parents=True, exist_ok=True)
                (repo / rel).write_text(content, encoding="utf-8")
            wf = repo / ".github/workflows/ci.yml"
            wf.parent.mkdir(parents=True)
            base = "          filters: |\n            rust:\n              - 'rust/**'\n"
            wf.write_text(base, encoding="utf-8")
            files = list(self.FILES)
            report = gate.verify(repo, ".github/workflows/ci.yml", "rust", files)
            self.assertEqual({i.path for i in report.uncovered}, self.inputs)
            extra = "".join(
                f"              - '{g}'\n"
                for g in ("docs/guide.md", "data/**", "fmt/**", "tests/data/**", "tools/**", "vendor/**", ".cargo/**")
            )
            wf.write_text(base + extra, encoding="utf-8")
            self.assertEqual(gate.verify(repo, ".github/workflows/ci.yml", "rust", files).uncovered, [])
            wf.write_text("          filters: |\n            rust:\n              - 'examples/**'\n", encoding="utf-8")
            with self.assertRaises(gate.FilterError):
                gate.verify(repo, ".github/workflows/ci.yml", "rust", files)


if __name__ == "__main__":
    unittest.main()
