"""scripts/ci/verify_ci_path_filters.py 与 paths_filter_semantics.py 的回归测试（Refs #797）。

覆盖：真实仓库正例；去掉 PR #993 补上的任一 glob 即失败的反例；dorny/paths-filter 语义——
picomatch glob 金标表（picomatch 2.3.1 与 4.0.7 实测一致的结果，含取反、``{}``、``[]``、
``()``/扩展 glob、开头的 ``/``、``./``、转义、``**`` 各特例与快速路径怪癖）、两版不一致或
依赖怪癖时判为“未知”、状态规则 / YAML 锚点 / ``predicate-quantifier`` 三值求值、过滤块
YAML 的正反例；字面量解析的极值（``format!`` 占位符、越出仓库根、仓库根本身、未入库路径、
URL、``rust/`` 内路径）；Cargo 清单编译键与仅打包键的区分；Cargo/rustup 祖先配置文件。
只依赖标准库，可用 ``python3 -m unittest tests/test_ci_path_filters.py`` 直接运行；
设置 ``PICOMATCH_DIFF_DIRS``（或存在 ``web/node_modules/picomatch`` 且有 ``node``）时
额外与真 picomatch 做随机差分。
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / "scripts" / "ci"))
import paths_filter_semantics as pfs  # noqa: E402
import verify_ci_path_filters as gate  # noqa: E402

WORKFLOW = REPO / gate.DEFAULT_WORKFLOW
PR_993_GLOBS = ("examples/**", "tests/fixtures/**", "scripts/eval/agent_ab/compiler.d.ts")
ALL_STATUSES = pfs.CHANGE_STATUSES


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


def _wf(body: str, quantifier: str | None = None) -> str:
    """把 filters YAML 主体包进一个 dorny/paths-filter 步骤。"""
    head = "jobs:\n  c:\n    steps:\n      - uses: dorny/paths-filter@v4\n        with:\n"
    if quantifier:
        head += f"          predicate-quantifier: {quantifier}\n"
    head += "          filters: |\n"
    return head + "".join(f"            {line}\n" for line in body.splitlines()) + "  next:\n    runs-on: x\n"


class RealRepositoryTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.report = gate.verify(REPO, gate.DEFAULT_WORKFLOW, "rust")
        cls.inputs = {i.path for i in cls.report.inputs}
        cls.internal = {i.path for i in cls.report.internal}

    def test_current_filter_covers_every_input(self):
        self.assertEqual(self.report.uncovered, [])
        self.assertEqual(self.report.unproven, [])
        self.assertEqual(self.report.dead_globs, [])
        self.assertEqual(self.report.quantifier, "some")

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

    def test_in_tree_inputs_are_checked_too(self):
        # rust/ 内的源码、清单、锁文件都逐个参与判定，取反排除误伤它们也会被抓到。
        self.assertIn("rust/cadpeek_rs/Cargo.toml", self.internal)
        self.assertIn("rust/cadpeek_rs/Cargo.lock", self.internal)
        self.assertTrue(any(p.endswith(".rs") for p in self.internal))
        self.assertTrue(all(p.startswith("rust/") for p in self.internal))

    def test_review_boundaries_hold(self):
        # 复核结论：其余外部引用都在 rust/** 内；web/dist 未入库；readme 只影响打包。
        self.assertFalse(any(p.startswith("rust/") for p in self.inputs))
        self.assertFalse(any(p.startswith("web/") for p in self.inputs | self.internal))
        self.assertNotIn("README.md", self.inputs)
        self.assertIn(("readme", "README.md"), self.report.packaging_only)

    def _evaluate(self, workflow_text: str) -> gate.Report:
        config, rules = gate.load_filter(workflow_text, "rust")
        report = gate.Report(inputs=list(self.report.inputs), internal=list(self.report.internal))
        return gate.evaluate(report, config, rules, self.inputs | self.internal)

    def _uncovered_without(self, *globs: str) -> set[str]:
        report = self._evaluate(_workflow_without(*globs))
        self.assertEqual(report.unproven, [])
        return {v.item.path for v in report.uncovered}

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

    def _variant(self, old: str, new: str, quantifier: str | None = None) -> str:
        text = WORKFLOW.read_text(encoding="utf-8")
        self.assertIn(old, text)
        text = text.replace(old, new, 1)
        if quantifier:
            text = re.sub(r"^(\s*)filters: \|", rf"\1predicate-quantifier: {quantifier}\n\1filters: |", text, 1, re.M)
        return text

    def test_valid_picomatch_syntax_is_evaluated_not_rejected(self):
        # 复核指出的缺陷：!、{}、[]、()、开头的 / 以前直接退出 2；现在按 dorny 语义求值。
        same = [
            ("- 'examples/**'\n              - 'tests/fixtures/**'", "- '{examples,tests/fixtures}/**'"),
            ("- 'rust/**'", "- 'rust/**'\n              - '!rust/target/**'"),  # some：取反 glob 只会多触发
            ("- 'rust/**'", "- 'rust/**'\n              - 'docs/@(a|b)/[a-c]*.!(md)'"),
            ("- 'rust/**'", "- 'rust/**'\n              - 'docs/v{1..3}/**'"),  # 未知但不影响结论
            ("- 'pyproject.toml'", "- '(pyproject).toml'"),
        ]
        for old, new in same:
            with self.subTest(new=new):
                report = self._evaluate(self._variant(old, new))
                self.assertEqual((report.uncovered, report.unproven), ([], []))

    def test_exclusions_that_hit_rust_inputs_are_caught(self):
        report = self._evaluate(
            self._variant("- 'rust/**'", "- 'rust/**'\n              - '!rust/**/tests/**'", "some-with-excludes")
        )
        self.assertTrue(report.uncovered)
        self.assertTrue(all("/tests/" in v.item.path for v in report.uncovered))
        self.assertEqual(report.unproven, [])

    def test_leading_slash_and_status_limits_are_real_gaps(self):
        report = self._evaluate(self._variant("- 'examples/**'", "- '/examples/**'"))
        self.assertEqual({v.item.path for v in report.uncovered}, {p for p in self.inputs if p.startswith("examples/")})
        self.assertEqual(report.dead_globs, ["/examples/**"])
        report = self._evaluate(self._variant("- 'examples/**'", "- added|modified: 'examples/**'"))
        self.assertTrue(report.uncovered)
        self.assertEqual(
            set(report.uncovered[0].statuses), {"copied", "deleted", "renamed", "unmerged", None}
        )

    def test_undecidable_glob_fails_with_reason_only_when_it_matters(self):
        report = self._evaluate(self._variant("- 'examples/**'", "- 'examples/***'"))
        self.assertEqual(report.uncovered, [])
        self.assertEqual({v.item.path for v in report.unproven}, {p for p in self.inputs if p.startswith("examples/")})
        self.assertEqual([g.raw for g in report.unknown_globs], ["examples/***"])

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
            self.assertIn("missed: added,copied,deleted,modified,renamed,unmerged,<other>", err)
            # 以前直接 exit 2 的语法：现在是合法 glob，结论由覆盖与否决定。
            wf.write_text(self._variant("- 'rust/**'", "- 'rust/{a,b}/**'"), encoding="utf-8")
            rc, _, err = _run_main(["--workflow", str(wf)])
            self.assertEqual(rc, 1)
            self.assertIn("WARNING: glob 'rust/{a,b}/**'", err)
            self.assertNotIn("unsupported", err)
            wf.write_text(self._variant("- 'examples/**'", "- 'examples/***'"), encoding="utf-8")
            rc, _, err = _run_main(["--workflow", str(wf)])
            self.assertEqual(rc, 1)
            self.assertIn("cannot be proven", err)
            self.assertIn("three or more consecutive '*'", err)
            # YAML 本身不合法（未加引号的 ! 是 YAML 标签），dorny 也会失败：exit 2。
            wf.write_text(self._variant("- 'rust/**'", "- !rust/**"), encoding="utf-8")
            rc, _, err = _run_main(["--workflow", str(wf)])
            self.assertEqual(rc, 2)
            self.assertIn("quote the glob", err)
        rc, _, err = _run_main(["--filter", "no-such-filter"])
        self.assertEqual(rc, 2)

    def test_ci_runs_this_gate_unconditionally(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        static = text.split("\n  static-gates:", 1)[1].split("\n  changes:", 1)[0]
        self.assertNotIn("if:", static)
        self.assertIn("python3 scripts/ci/verify_ci_path_filters.py", static)
        self.assertIn("python3 -m unittest tests/test_ci_path_filters.py", static)


class GlobGoldenTest(unittest.TestCase):
    """picomatch(pattern, {dot: true}) 金标：picomatch 2.3.1 与 4.0.7 实测结果相同。"""

    CASES = [
        ('rust/**', 'rust/cadpeek_rs/Cargo.toml', True),
        ('rust/**', 'rust/.cargo/config.toml', True),
        ('rust/**', 'rust', True),
        ('rust/**', 'rustacean/x.rs', False),
        ('rust/**', 'x/rust/a.rs', False),
        ('examples/**', 'examples2/a.js', False),
        ('scripts/eval/agent_ab/compiler.d.ts', 'scripts/eval/agent_ab/compiler.d.tsx', False),
        ('scripts/eval/agent_ab/compiler.d.ts', 'scripts/eval/agent_ab/compilerXd.ts', False),
        ('scripts/*.py', 'scripts/a.py', True),
        ('scripts/*.py', 'scripts/ci/a.py', False),
        ('a/**/b.txt', 'a/b.txt', True),
        ('a/**/b.txt', 'a/x/y/b.txt', True),
        ('a/?.txt', 'a/1.txt', True),
        ('a/?.txt', 'a/12.txt', False),
        ('a/**/*', 'a', False),
        ('a/**/*', 'a/b', True),
        ('*/**', 'a', False),
        ('*/**', 'a/b', True),
        ('**/b', 'b', True),
        ('**/b', 'x/y/b', True),
        ('**', 'x/.y/z', True),
        ('a/**b', 'a/x/b', False),
        ('a/**b', 'a/xb', True),
        ('**.x', 'a/b.x', True),
        ('*.x', 'a/b.x', False),
        ('*.*', 'a.', False),
        ('a.*', 'a.', True),
        ('a{.*,b}', 'a.', False),
        ('a{.*,b}', 'a.c', True),
        ('.*', '.x', True),
        ('x/.*', 'x/.git', True),
        ('!rust/**', 'src/a.py', True),
        ('!rust/**', 'rust/a.rs', False),
        ('!!rust/**', 'rust/a.rs', True),
        ('!!!rust/**', 'rust/a.rs', False),
        ('!!(a)', 'a', True),
        ('!!(a)', 'b', False),
        ('/rust/**', 'rust/a.rs', False),
        ('./rust/**', 'rust/a.rs', True),
        ('././rust/**', 'rust/a.rs', True),
        ('!./rust/**', 'rust/a.rs', False),
        ('./!rust/**', 'rust/a.rs', False),
        ('{examples,tests/fixtures}/**', 'tests/fixtures/x.dwg', True),
        ('{examples,tests/fixtures}/**', 'tests/x.py', False),
        ('rust/**/*.{rs,toml}', 'rust/a/Cargo.toml', True),
        ('rust/**/*.{rs,toml}', 'rust/a/x.md', False),
        ('a/{b,c/{d,e}}/f', 'a/c/e/f', True),
        ('a{,.rs}', 'a', True),
        ('a{b}', 'a{b}', True),
        ('a{b}', 'ab', False),
        ('{a,b}', '{a,b}', True),
        ('{}', '{}', True),
        ('[ab].rs', 'a.rs', True),
        ('[ab].rs', '[ab].rs', True),
        ('[a-c].rs', 'b.rs', True),
        ('[a-c].rs', 'd.rs', False),
        ('[^a].rs', 'b.rs', True),
        ('[^a]x', 'bx', True),
        ('a[^b]c', 'a/c', False),
        ('a[/]c', 'a/c', True),
        ('[!a].rs', 'a.rs', True),
        ('[!a].rs', '!.rs', True),
        ('[]a].rs', '].rs', True),
        ('[a', '[a', True),
        ('@(src|tests)/*.rs', 'tests/a.rs', True),
        ('@(src|tests)/*.rs', 'bench/a.rs', False),
        ('?(a)b', 'b', True),
        ('?(a)b', 'ab', True),
        ('+(a)b', 'aaab', True),
        ('*(a|b)c', 'ababc', True),
        ('!(target)/**', 'src/x', True),
        ('!(target)/**', 'target/x', False),
        ('x.!(md)', 'x.rs', True),
        ('x.!(md)', 'x.md', False),
        ('(a|b)/c', 'b/c', True),
        ('a|b', 'a|b', True),
        ('a|b', 'a', False),
        ('x/a|b', 'b', True),
        ('a)', 'a)', True),
        ('x/a\\*b', 'x/a*b', True),
        ('x/a\\*b', 'x/axb', False),
        ('a\\/b', 'a/b', True),
        ('x/a\\.b', 'x/a.b', True),
        ('x/a\\.b', 'x/axb', False),
        ('a+b', 'a+b', True),
        ('a@b', 'a@b', True),
        ('a$b', 'a$b', True),
        ('a^b', 'a^b', True),
        ('a!b', 'a!b', True),
        ('c#.rs', 'c#.rs', True),
        ('a b/c', 'a b/c', True),
    ]

    def test_golden_table(self):
        for pattern, path, expected in self.CASES:
            with self.subTest(pattern=pattern, path=path):
                glob = pfs.compile_glob(pattern)
                self.assertTrue(glob.known, glob.unknown_reason)
                self.assertIs(glob.match(path), expected)

    # 这些写法在 picomatch 2.3.1 与 4.0.7 之间结果不同（如 '***(a|b)' 对 'c'：2.x 命中、4.x
    # 不命中），或交给正则引擎解释（'\b' 是单词边界、'(?' 是正则语法、']' 后的 '+' 是量词），
    # 必须判为未知而不是猜一个结果。
    UNKNOWN = [
        "f{1..3}",
        "a/{1..10}/b",
        "a/***",
        "***(a|b)",
        "**(a)",
        "a/**{b,c}",
        "a/x\\b",
        "a/\\\\b",
        'a/"b"',
        "[[:alpha:]]/x",
        "a/[b\\]c]",
        "a/(?:b)",
        "a/[bc]+",
        "a/+(a|aa)",
        "a/!(b/c)",
        "a/{b,c",
        "a/(b",
        "a/[c-a]",
        "a)/(b)",
    ]

    def test_unknown_constructs(self):
        for pattern in self.UNKNOWN:
            with self.subTest(pattern=pattern):
                glob = pfs.compile_glob(pattern)
                self.assertFalse(glob.known)
                self.assertTrue(glob.unknown_reason)
                self.assertIsNone(glob.match("a/b"))
                self.assertIs(glob.match(pattern), True)  # picomatch.test 的整串相等快路径

    def test_whole_pattern_replacements_and_empty(self):
        self.assertIs(pfs.compile_glob("***").match("x"), True)  # REPLACEMENTS: *** -> *
        self.assertIs(pfs.compile_glob("***").match("x/y"), False)
        self.assertIs(pfs.compile_glob("**/**").match("x/y/z"), True)
        with self.assertRaises(pfs.FilterSyntaxError):
            pfs.compile_glob("")

    def test_paths_outside_the_git_domain_are_undecided(self):
        glob = pfs.compile_glob("**")
        for path in ("", "/a", "a/", "a//b", "a/./b", "a/../b", "a\nb"):
            with self.subTest(path=path):
                self.assertIsNone(glob.match(path))
        self.assertIs(glob.match("a/.b/c"), True)


class PicomatchDifferentialTest(unittest.TestCase):
    """与真 picomatch 随机差分：已知结论必须与 picomatch 完全一致。"""

    ATOMS = [
        "a", "b", "ab", ".", ".x", "x.rs", "*", "**", "?", "{a,b}", "{a,}", "{a,{b,c}}", "{a/b,c}", "{a}",
        "[ab]", "[^a]", "[!a]", "[a-c]", "[]a]", "[/]", "@(a|b)", "?(a)", "+(a)", "*(a|b)", "!(a)", "(a|b)",
        "\\*", "|", ",", "}", "]", ")", "+", "@", "!", "$", "-", " ", "**/", "/**", "./",
    ]
    SEGMENTS = ["a", "b", "ab", "aa", "x", ".x", "a.", "x.rs", "x.d.ts", "{a,b}", "[ab]", "!a", "a|b", "a+b", "(a)"]

    @staticmethod
    def _dirs() -> list[str]:
        env = os.environ.get("PICOMATCH_DIFF_DIRS")
        if env:
            return [d for d in env.split(os.pathsep) if d]
        local = REPO / "web" / "node_modules" / "picomatch"
        return [str(local)] if (local / "package.json").is_file() else []

    def test_random_patterns_agree_with_picomatch(self):
        dirs = self._dirs()
        if not dirs or not shutil.which("node"):
            self.skipTest("node / picomatch not available")
        rnd = random.Random(797)
        paths = sorted({"/".join(rnd.choice(self.SEGMENTS) for _ in range(rnd.randint(1, 4))) for _ in range(200)})
        patterns = set()
        while len(patterns) < 1500:
            pat = "/".join(
                "".join(rnd.choice(self.ATOMS) for _ in range(rnd.randint(1, 3))) for _ in range(rnd.randint(1, 3))
            )
            patterns.add(rnd.choice(["", "", "", "!", "./", "/"]) + pat)
        patterns = sorted(patterns)
        script = (
            "const pm=require(process.argv[1]);const {patterns,paths}=JSON.parse(require('fs').readFileSync(0,'utf8'));"
            "process.stdout.write(JSON.stringify(patterns.map(p=>{let m;try{m=pm(p,{dot:true})}catch(e){return null}"
            "return paths.map(s=>m(s)?1:0)})))"
        )
        for d in dirs:
            proc = subprocess.run(
                ["node", "-e", script, d],
                input=json.dumps({"patterns": patterns, "paths": paths}),
                capture_output=True, text=True, check=True,
            )
            truth = json.loads(proc.stdout)
            known = 0
            for pattern, row in zip(patterns, truth):
                if row is None:
                    continue
                glob = pfs.compile_glob(pattern)
                if not glob.known:
                    continue
                known += 1
                for path, bit in zip(paths, row):
                    with self.subTest(picomatch=d, pattern=pattern, path=path):
                        self.assertIs(glob.match(path), bool(bit))
            self.assertGreater(known, 500)


class FilterSemanticsTest(unittest.TestCase):
    def rules(self, body: str, quantifier: str | None = None) -> tuple[list, str]:
        cfg = pfs.parse_paths_filter(_wf(body, quantifier))
        return cfg.rules["rust"], cfg.quantifier

    def verdict(self, body: str, path: str, quantifier: str | None = None):
        rules, q = self.rules(body, quantifier)
        return pfs.covers(rules, path, q)

    def test_some_every_and_some_with_excludes(self):
        body = "rust:\n  - 'rust/**'\n  - '!rust/target/**'"
        self.assertIs(self.verdict(body, "rust/target/x")[0], True)  # some：!glob 命中其余一切
        self.assertIs(self.verdict(body, "src/a.py")[0], True)
        self.assertIs(self.verdict(body, "rust/target/x", "some-with-excludes")[0], False)
        self.assertIs(self.verdict(body, "rust/a.rs", "some-with-excludes")[0], True)
        self.assertIs(self.verdict(body, "src/a.py", "some-with-excludes")[0], False)
        self.assertIs(self.verdict(body, "rust/a.rs", "every")[0], True)
        self.assertIs(self.verdict(body, "rust/target/x", "every")[0], False)
        # 只有取反 glob 的 some-with-excludes 永远不命中；空过滤的 every 恒真（Array.every([])）
        self.assertIs(self.verdict("rust:\n  - '!x/**'", "a", "some-with-excludes")[0], False)

    def test_status_rules_cover_only_their_statuses(self):
        verdict, missing = self.verdict("rust:\n  - added|Modified : 'rust/**'", "rust/a.rs")
        self.assertIs(verdict, False)
        self.assertEqual(missing, ["copied", "deleted", "renamed", "unmerged", None])
        body = "rust:\n  - added|modified: 'rust/**'\n  - 'rust/**/*.rs'"
        self.assertIs(self.verdict(body, "rust/a.rs")[0], True)
        self.assertIs(self.verdict(body, "rust/Cargo.toml")[0], False)

    def test_unknown_propagates_with_kleene_logic(self):
        body = "rust:\n  - 'rust/**'\n  - 'rust/{1..3}'"
        self.assertIs(self.verdict(body, "rust/a.rs")[0], True)  # True 吸收未知
        self.assertIsNone(self.verdict(body, "rust2/1")[0])
        self.assertIs(self.verdict("rust:\n  - 'rust/**'\n  - '!src/{1..3}'", "src/x", "some-with-excludes")[0], False)
        self.assertIsNone(self.verdict("rust:\n  - 'rust/**'\n  - '!rust/{1..3}'", "rust/1", "some-with-excludes")[0])

    def test_yaml_forms_from_dorny_docs(self):
        body = (
            "shared: &shared\n"
            "  - 'shared/**'  # comment\n"
            "rust:\n"
            "  - *shared\n"
            "  - \"examples/**\"\n"
            "  - tests/fixtures/**\n"
            "  - added|modified: ['a/**', \"b/**\"]\n"
            "  - deleted:\n"
            "      - 'c/**'\n"
            "      - 'd/**'\n"
            "    renamed: 'e/**'\n"
            "  - 'it''s/**'\n"
        )
        cfg = pfs.parse_paths_filter(_wf(body, "'every'"))
        self.assertEqual(cfg.quantifier, "every")
        self.assertEqual(
            cfg.raw["rust"],
            ["shared/**", "examples/**", "tests/fixtures/**", "a/**", "b/**", "c/**", "d/**", "e/**", "it's/**"],
        )
        statuses = [r.status for r in cfg.rules["rust"]]
        self.assertEqual(
            statuses,
            [None, None, None, frozenset({"added", "modified"}), frozenset({"deleted"}), frozenset({"renamed"}), None],
        )

    def test_yaml_errors(self):
        bad = {
            "rust:\n  - 'a/**'\nrust:\n  - 'b/**'": "duplicate",
            "rust:\n  - *nope": "unknown YAML alias",
            "rust:\n  - !a/**": "quote the glob",
            "rust:\n  - {a,b}/**": "quote the glob",
            "rust:\n  - added:": "has no glob",
            "rust:\n  - added: ['a'": "unterminated",
            "rust:\n  oops": "cannot parse",
            "rust:\n  - ''": "empty glob",
        }
        for body, message in bad.items():
            with self.subTest(body=body):
                with self.assertRaisesRegex(pfs.FilterSyntaxError, message):
                    pfs.parse_paths_filter(_wf(body))
        with self.assertRaisesRegex(pfs.FilterSyntaxError, "predicate-quantifier"):
            pfs.parse_paths_filter(_wf("rust:\n  - 'a'", "any"))
        with self.assertRaises(pfs.FilterSyntaxError):
            pfs.parse_paths_filter("jobs: {}\n")

    def test_quantifier_is_read_only_from_the_same_with_block(self):
        text = _wf("rust:\n  - 'a/**'") + "      - uses: other\n        with:\n          predicate-quantifier: every\n"
        self.assertEqual(pfs.parse_paths_filter(text).quantifier, "some")


class SyntheticTreeTest(unittest.TestCase):
    FILES = {
        "rust/a/Cargo.toml": (
            '[workspace]\nmembers = [".", "../crates/b"]\n'
            '[package]\nname = "a"\nversion = "0.1.0"\nreadme = "../../README.md"\n'
            'license-file = "../../LICENSE"\nbuild = "../../tools/build.rs"\n'
            '[dependencies]\nv = { path = "../../vendor/v" }\nb = { path = "../crates/b" }\n'
        ),
        "rust/crates/b/Cargo.toml": '[package]\nname = "b"\nversion = "0.1.0"\n',
        "rust/a/src/lib.rs": (
            '#[path = "../../plugins/mod.rs"]\nmod plugins;\n'
            'const S: &str = include_str!("stdlib.js");\n'  # 不含 / 的 include：相对文件目录
            'const T: &[u8] = include_bytes! ( "templates/t.html" );\n'
        ),
        "rust/a/src/stdlib.js": "",
        "rust/a/src/templates/t.html": "",
        "rust/a/templates/t.html": "",
        "rust/plugins/mod.rs": "",
        "rust/a/assets/data.bin": "",
        "rust/a/README.md": "",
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
                'let asset = include_bytes!("../assets/data.bin");',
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
    EXTERNAL = {
        "docs/guide.md",  # include_str! 相对文件目录
        "data/a.bin",  # 清单目录 join 一个目录：目录下全部受跟踪文件
        "data/sub/b.bin",
        "fmt/one.dxf",  # format! 占位符截到目录
        "tests/data/x.json",  # 仓库根相对
        "tools/build.rs",  # package.build
        "vendor/v/Cargo.toml",  # path 依赖
        "vendor/v/src/lib.rs",
        ".cargo/config.toml",  # Cargo 分层配置
    }

    def setUp(self):
        self.tracked = gate.TrackedTree(self.FILES)
        self.report = gate.collect_external_inputs(self.tracked, self.FILES.__getitem__)
        self.inputs = {i.path for i in self.report.inputs}
        self.internal = {i.path for i in self.report.internal}

    def test_resolution_rules(self):
        self.assertEqual(self.inputs, self.EXTERNAL)
        self.assertNotIn("docs/other.md", self.inputs)

    def test_in_tree_inputs(self):
        self.assertEqual(
            self.internal,
            {
                "rust/a/Cargo.toml",
                "rust/crates/b/Cargo.toml",
                "rust/a/src/lib.rs",
                "rust/plugins/mod.rs",
                "rust/a/tests/t.rs",
                "rust/a/assets/data.bin",  # include_bytes! 引用的 rust/ 内非源码文件
                "rust/a/src/stdlib.js",
                "rust/a/src/templates/t.html",
            },
        )
        # "../.." 从 tests/ 解析到 rust/ 本身：与仓库根一样只是拼接基准，不把整个 rust/ 拉进来
        self.assertNotIn("rust/a/README.md", self.internal)
        self.assertNotIn("rust/a/templates/t.html", self.internal)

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
            files = list(self.FILES)
            wf.write_text(_wf("rust:\n  - 'rust/**'"), encoding="utf-8")
            report = gate.verify(repo, ".github/workflows/ci.yml", "rust", files)
            self.assertEqual({v.item.path for v in report.uncovered}, self.EXTERNAL)
            extra = "".join(
                f"\n  - '{g}'"
                for g in ("docs/guide.md", "{data,fmt,tools,vendor}/**", "tests/data/**", ".cargo/**")
            )
            wf.write_text(_wf("rust:\n  - 'rust/**'" + extra), encoding="utf-8")
            report = gate.verify(repo, ".github/workflows/ci.yml", "rust", files)
            self.assertEqual((report.uncovered, report.unproven), ([], []))
            # 排除 rust/ 内被 include_bytes! 的资源：精确报出这一项
            wf.write_text(
                _wf("rust:\n  - 'rust/**'" + extra + "\n  - '!rust/**/assets/**'", "some-with-excludes"),
                encoding="utf-8",
            )
            report = gate.verify(repo, ".github/workflows/ci.yml", "rust", files)
            self.assertEqual([v.item.path for v in report.uncovered], ["rust/a/assets/data.bin"])
            # 过滤里没有 rust/**：rust/ 内输入全部报出（以前只用一个哨兵路径兜底）
            wf.write_text(_wf("rust:\n  - 'examples/**'"), encoding="utf-8")
            report = gate.verify(repo, ".github/workflows/ci.yml", "rust", files)
            self.assertEqual({v.item.path for v in report.uncovered}, self.EXTERNAL | self.internal)


if __name__ == "__main__":
    unittest.main()
