"""scripts/ci/verify_ci_path_filters.py 与 scripts/ci/picomatch_compat.py 的回归测试（Refs #797）。

覆盖：

* 真实仓库正例；去掉 PR #993 补上的任一 glob 即失败的反例；冻结的修复前主线 ``ci.yml``
  （``tests/fixtures/ci_path_filters/ci_pre_993_fe153e8.yml``，按 blob 哈希锁定）复现原缺陷。
* glob 引擎与 ``dorny/paths-filter@v4`` 捆绑的 picomatch 2.3.1 逐字一致：固定判定表
  （``tests/fixtures/ci_path_filters/picomatch_2.3.1_oracle.json``）比对正则源码、取反标志与
  命中结果；设置 ``PICOMATCH_2_3_DIR`` 时再与真 picomatch 做随机差分。
* 复核指出的边界：``!``、``{}``、``[]``、``()``/扩展 glob、开头的 ``/`` 与 ``./`` 不再以
  “不支持的语法”失败，而是按真实语义求值；求值结果为不覆盖时报 1，而不是 2。
* paths-filter 语义：``some``/``every``/``some-with-excludes`` 量词、按变更状态限定的条目、
  锚点/别名、``filters`` 配置文件路径、非法量词与 GitHub 表达式失败关闭。
* 输入推导：字面量解析极值、Cargo 编译键与仅打包键、Cargo/rustup 祖先配置、rust/ 内部输入。

只依赖标准库，可用 ``python3 -m unittest tests/test_ci_path_filters.py`` 直接运行。
"""

from __future__ import annotations

import contextlib
import hashlib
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
import picomatch_compat as pm  # noqa: E402
import verify_ci_path_filters as gate  # noqa: E402

WORKFLOW = REPO / gate.DEFAULT_WORKFLOW
ORACLE = REPO / "tests" / "fixtures" / "ci_path_filters" / "picomatch_2.3.1_oracle.json"
PR_993_GLOBS = ("examples/**", "tests/fixtures/**", "scripts/eval/agent_ab/compiler.d.ts")
# PR #993/#1003 合入前主线的 ci.yml 原样快照（``git show fe153e8:.github/workflows/ci.yml``）。
PRE_993_WORKFLOW = REPO / "tests" / "fixtures" / "ci_path_filters" / "ci_pre_993_fe153e8.yml"
PRE_993_WORKFLOW_BLOB = "c348551a3c43bff9bf8f7923a1cf4d66c595c1cc"
ALL = gate.CHANGE_STATUSES


def _workflow_without(*globs: str) -> str:
    text = WORKFLOW.read_text(encoding="utf-8")
    for g in globs:
        line = re.compile(rf"^\s*- '{re.escape(g)}'\n", re.M)
        # 只删 rust 过滤块中的条目：rust 块在 python 块之前，count=1 即首个出现。
        text, n = line.subn("", text, count=1)
        assert n == 1, g
    return text


def _workflow_with_rust_globs(*globs: str, quantifier: str | None = None) -> str:
    """在 rust 过滤块末尾追加条目，并可设置 predicate-quantifier。"""
    text = WORKFLOW.read_text(encoding="utf-8")
    anchor = "              - 'scripts/ci/**'\n"
    assert text.count(anchor) >= 1
    text = text.replace(anchor, anchor + "".join(f"              - '{g}'\n" for g in globs))
    if quantifier is not None:
        text = text.replace("          filters: |\n", f"          predicate-quantifier: '{quantifier}'\n          filters: |\n", 1)
    return text


def _run_main(args: list[str]) -> tuple[int, str, str]:
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        rc = gate.main(args)
    return rc, out.getvalue(), err.getvalue()


def _bits(hexstr: str, n: int) -> str:
    return "".join(f"{int(c, 16):04b}" for c in hexstr)[:n]


def _filter(yaml_text: str, quantifier: str = "some", name: str = "rust") -> gate.PathFilter:
    return gate.build_filters(yaml_text, quantifier)[name]


# ----------------------------------------------------------------- real repo


class RealRepositoryTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.report = gate.verify(REPO, gate.DEFAULT_WORKFLOW, "rust")
        cls.inputs = {i.path for i in cls.report.inputs}
        cls.all_inputs = cls.report.internal_inputs + cls.report.inputs

    def test_current_filter_covers_every_input_for_every_status(self):
        self.assertEqual(self.report.uncovered, [])
        self.assertTrue(self.report.internal_inputs)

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
        internal = {i.path for i in self.report.internal_inputs}
        self.assertIn("rust/crates/cad-web/assets/web-ui.pack", internal)  # include_bytes! 资源
        self.assertIn("rust/cadpeek_rs/Cargo.lock", internal)

    def test_review_boundaries_hold(self):
        # 复核结论：外部输入里没有 rust/、web/ 路径；web/dist 未入库；readme 只影响打包。
        self.assertFalse(any(p.startswith("rust/") for p in self.inputs))
        self.assertFalse(any(p.startswith("web/") for p in self.inputs))
        self.assertNotIn("README.md", self.inputs)
        self.assertIn(("readme", "README.md"), self.report.packaging_only)

    def _uncovered(self, workflow_text: str) -> set[str]:
        pf = gate.load_path_filter(workflow_text, "rust", REPO)
        return {u.path for u in gate.uncovered_inputs(self.all_inputs, pf)}

    def test_gate_rejects_the_pre_993_filter(self):
        self.assertEqual(self._uncovered(_workflow_without(*PR_993_GLOBS)), self.inputs)

    def test_pre_993_main_workflow_reproduces_the_defect(self):
        # 用冻结的历史文件复现原缺陷，而不是读会随合入移动的 origin/main：
        # 修复合入主线后 origin/main 即带修复，旧写法在主线及其后所有 PR 上必然失败。
        self.assertEqual(self._uncovered(PRE_993_WORKFLOW.read_text(encoding="utf-8")), self.inputs)

    def test_pre_993_fixture_is_the_verbatim_historical_workflow(self):
        # 按 git blob 哈希锁定来源（浅克隆也能校验）；换行统一为 LF，不受 autocrlf 影响。
        data = PRE_993_WORKFLOW.read_bytes().replace(b"\r\n", b"\n")
        blob = hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()
        self.assertEqual(blob, PRE_993_WORKFLOW_BLOB)
        # 反例：PR #993 三类输入在冻结文件下全部漏判，在当前工作流下全部命中；
        # 两边都命中的 rust/ 内部输入说明差异只来自这三条 glob。
        old = gate.load_path_filter(PRE_993_WORKFLOW.read_text(encoding="utf-8"), "rust", REPO)
        cur = gate.load_path_filter(WORKFLOW.read_text(encoding="utf-8"), "rust", REPO)
        for path in ("examples/apartment.json", "tests/fixtures/public_dwgs/canteen.dwg",
                     "scripts/eval/agent_ab/compiler.d.ts"):
            for status in ALL:
                with self.subTest(path=path, status=status):
                    self.assertFalse(old.matches(path, status))
                    self.assertTrue(cur.matches(path, status))
        for status in ALL:
            self.assertTrue(old.matches("rust/cadpeek_rs/Cargo.lock", status))

    def test_each_pr_993_glob_is_necessary(self):
        prefixes = {
            "examples/**": "examples/",
            "tests/fixtures/**": "tests/fixtures/",
            "scripts/eval/agent_ab/compiler.d.ts": "scripts/eval/agent_ab/compiler.d.ts",
        }
        for glob, prefix in prefixes.items():
            with self.subTest(glob=glob):
                uncovered = self._uncovered(_workflow_without(glob))
                self.assertTrue(uncovered)
                self.assertTrue(all(p.startswith(prefix) for p in uncovered), uncovered)

    def test_review_syntax_is_evaluated_not_rejected(self):
        # 等价改写：用 {}、[]、@()、./ 重写三条 glob 仍然全覆盖。
        text = _workflow_without(*PR_993_GLOBS)
        text = text.replace(
            "              - 'rust/**'\n",
            "              - './rust/**'\n"
            "              - '{examples,tests/fixtures}/**'\n"
            "              - 'scripts/eval/agent_ab/@(compiler).d.[t]s'\n",
            1,
        )
        self.assertEqual(self._uncovered(text), set())
        # 开头的 / 永远匹配不到仓库相对路径：按真实语义报未覆盖，而不是语法错误。
        text = _workflow_without("examples/**").replace("              - 'rust/**'\n", "              - 'rust/**'\n              - '/examples/**'\n", 1)
        uncovered = self._uncovered(text)
        self.assertTrue(uncovered and all(p.startswith("examples/") for p in uncovered))

    def test_negation_under_default_quantifier_matches_everything_else(self):
        # some（缺省）下 '!x' 命中一切非 x 的路径：paths-filter 的真实行为，门禁不得误报。
        self.assertEqual(self._uncovered(_workflow_with_rust_globs("!docs/**")), set())

    def test_excludes_are_checked_against_internal_inputs(self):
        wf = _workflow_with_rust_globs("!**/*.pack", quantifier="some-with-excludes")
        self.assertEqual(self._uncovered(wf), {"rust/crates/cad-web/assets/web-ui.pack"})
        wf = _workflow_with_rust_globs("!**/*.md", quantifier="some-with-excludes")
        self.assertIn("examples/drawing.md", self._uncovered(wf))

    def test_every_quantifier(self):
        uncovered = self._uncovered(_workflow_with_rust_globs(quantifier="every"))
        self.assertIn("rust/cadpeek_rs/Cargo.lock", uncovered)  # every 下 rust/** 与 examples/** 不能同时命中

    def test_status_limited_entry_does_not_count_as_coverage(self):
        text = _workflow_without("scripts/eval/agent_ab/compiler.d.ts").replace(
            "              - 'rust/**'\n",
            "              - 'rust/**'\n              - added|modified: 'scripts/eval/agent_ab/compiler.d.ts'\n",
            1,
        )
        pf = gate.load_path_filter(text, "rust", REPO)
        bad = {u.path: u.statuses for u in gate.uncovered_inputs(self.all_inputs, pf)}
        self.assertEqual(bad, {"scripts/eval/agent_ab/compiler.d.ts": ("copied", "deleted", "renamed", "unmerged")})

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
            self.assertIn("misses all changes", err)
            # 以前报“unsupported glob”退出 2；现在按真实语义求值：只覆盖 rust/{a,b} 时报未覆盖。
            wf.write_text(
                WORKFLOW.read_text(encoding="utf-8").replace("- 'rust/**'", "- 'rust/{a,b}/**'", 1),
                encoding="utf-8",
            )
            rc, _, err = _run_main(["--workflow", str(wf)])
            self.assertEqual(rc, 1)
            self.assertIn("rust/cadpeek_rs/Cargo.lock", err)
            for bad in (
                _workflow_with_rust_globs(quantifier="sometimes"),  # paths-filter 自身也拒绝
                WORKFLOW.read_text(encoding="utf-8").replace("- 'rust/**'", "- 1", 1),  # 非字符串条目
                WORKFLOW.read_text(encoding="utf-8").replace("- 'rust/**'", "- '${{ env.X }}'", 1),
            ):
                wf.write_text(bad, encoding="utf-8")
                rc, _, err = _run_main(["--workflow", str(wf)])
                self.assertEqual(rc, 2, err)
        rc, _, err = _run_main(["--filter", "no-such-filter"])
        self.assertEqual(rc, 2)

    def test_ci_runs_this_gate_unconditionally(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        static = text.split("\n  static-gates:", 1)[1].split("\n  changes:", 1)[0]
        self.assertNotIn("if:", static)
        self.assertIn("python3 scripts/ci/verify_ci_path_filters.py", static)
        self.assertIn("python3 -m unittest tests/test_ci_path_filters.py", static)

    def test_workflow_pins_the_engine_this_gate_ports(self):
        # 引擎移植的是 paths-filter v4 捆绑的 picomatch 2.3.1；升级 action 主版本时需重新核对。
        uses = re.findall(r"uses:\s*dorny/paths-filter@(\S+)", WORKFLOW.read_text(encoding="utf-8"))
        self.assertEqual(uses, ["v4"])


# ------------------------------------------------------------ web filter

WEB_ROOT = "web"
WEB_SOURCE_SUFFIXES = (".ts", ".tsx", ".mts", ".cts", ".js", ".mjs", ".cjs")
# 引号或反引号包住、以 ``../`` 开头、不含模板插值的字面量。
_WEB_RELATIVE_LITERAL = re.compile(r"""(['"`])(\.\./[^'"`$\n\\]*)\1""")


def collect_web_external_inputs(tracked: gate.TrackedTree, read_text) -> list[gate.ExternalInput]:
    """``web/`` 下脚本与测试读取的 ``web/`` 外受跟踪文件（PR #1304 复核）。

    与 Rust 侧同一套保守上界：每个 ``'../…'`` 字面量分别相对所在文件目录（``new URL(…, import.meta.url)``、
    ``path.join(here, …)``）和 ``web/`` 包根（``path.join(root, …)``，root 为 ``web/``）解析；只保留落在
    ``web/`` 外、命中受跟踪文件或目录的结果，引用文件的祖先目录（拼接基准）不算。
    盲区：分段拼接（``path.join(here, '..', 'docs', …)``）与运行时拼出的路径。
    """
    found: dict[str, gate.ExternalInput] = {}
    for rel in tracked.files:
        if not gate.is_under(rel, WEB_ROOT) or not rel.endswith(WEB_SOURCE_SUFFIXES):
            continue
        file_dir = Path(rel).parent.as_posix()
        for lineno, line in enumerate(read_text(rel).splitlines(), 1):
            if "../" not in line:
                continue
            for m in _WEB_RELATIVE_LITERAL.finditer(line):
                for base in (file_dir, WEB_ROOT):
                    resolved = gate.normalize(gate.PurePosixPath(base), m.group(2))
                    if resolved is None or gate.is_under(resolved, WEB_ROOT) or gate.is_under(rel, resolved):
                        continue
                    for f in tracked.resolve(resolved):
                        found.setdefault(f, gate.ExternalInput(f, f"{rel}:{lineno}"))
    return list(found.values())


class WebFilterRepositoryInputsTest(unittest.TestCase):
    """``web`` 过滤必须命中 web 测试读取的 ``web/`` 外输入，否则只改这些输入的 PR 跳过 ``npm test``。"""

    @classmethod
    def setUpClass(cls):
        tracked = gate.TrackedTree(gate.git_tracked_files(REPO))
        cls.inputs = collect_web_external_inputs(
            tracked, lambda rel: (REPO / rel).read_text(encoding="utf-8", errors="replace")
        )
        cls.paths = {i.path for i in cls.inputs}

    def _uncovered(self, workflow_text: str) -> set[str]:
        pf = gate.load_path_filter(workflow_text, "web", REPO)
        return {u.path for u in gate.uncovered_inputs(self.inputs, pf)}

    def test_known_inputs_are_discovered(self):
        self.assertIn("docs/api_surface.json", self.paths)  # web/server/apiSurface.test.ts
        self.assertIn("tests/fixtures/public_dwgs/canteen.dwg", self.paths)  # store.ts / cli.smoke.ts
        self.assertFalse(any(gate.is_under(p, WEB_ROOT) for p in self.paths))

    def test_current_web_filter_covers_every_input_for_every_status(self):
        self.assertEqual(self._uncovered(WORKFLOW.read_text(encoding="utf-8")), set())

    def test_dropping_api_surface_reproduces_the_pr_1304_defect(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        line = "              - 'docs/api_surface.json'\n"
        self.assertEqual(text.count(line), 1)
        self.assertIn("docs/api_surface.json", self._uncovered(text.replace(line, "")))

    def test_scanner_resolution_rules(self):
        tracked = gate.TrackedTree([
            "web/server/a.test.ts",
            "web/server/b.ts",
            "web/shared/types.ts",
            "docs/api_surface.json",
            "docs/other.md",
            "tests/fixtures/public_dwgs/x.dwg",
        ])
        sources = {
            "web/server/a.test.ts": "\n".join([
                "readFileSync(path.join(here, '../../docs/api_surface.json'))",  # 相对文件目录
                "import type { T } from '../shared/types.ts'",  # web/ 内，不算
                "const p = path.join(root, `../tests/fixtures/public_dwgs/x.dwg`)",  # 相对 web/ 包根
                "new URL(`../../${name}.json`, import.meta.url)",  # 模板插值，跳过
                "path.join(here, '../..')",  # 仓库根是拼接基准
                "'../../docs/missing.json'",  # 未入库，不算
            ]),
            "web/server/b.ts": "const s = '/docs/${id}'",
        }
        got = {i.path: i.origin for i in collect_web_external_inputs(tracked, lambda rel: sources.get(rel, ""))}
        self.assertEqual(got, {
            "docs/api_surface.json": "web/server/a.test.ts:1",
            "tests/fixtures/public_dwgs/x.dwg": "web/server/a.test.ts:3",
        })


# ------------------------------------------------------------- glob engine


class PicomatchOracleTest(unittest.TestCase):
    """与真 picomatch 2.3.1 生成的判定表逐条比对。"""

    @classmethod
    def setUpClass(cls):
        cls.oracle = json.loads(ORACLE.read_text(encoding="utf-8"))

    def test_oracle_provenance(self):
        self.assertEqual(self.oracle["picomatch"], "2.3.1")
        self.assertEqual(self.oracle["options"], {"dot": True})
        self.assertGreater(len(self.oracle["cases"]), 500)

    def test_regex_source_negation_and_matches_are_identical(self):
        paths = self.oracle["paths"]
        for case in self.oracle["cases"]:
            pattern = case["pattern"]
            with self.subTest(pattern=pattern):
                source, negated = pm.make_re_source(pattern)
                matcher = pm.compile_glob(pattern)
                self.assertIs(negated, case["negated"])
                if case["source"] == "$^":  # JS 也编译失败，picomatch 退化为永不匹配
                    self.assertEqual(matcher.regex.pattern, "(?!)")
                else:
                    self.assertEqual(source.replace("\\/", "/"), case["source"].replace("\\/", "/"))
                got = "".join("1" if matcher(p) else "0" for p in paths)
                self.assertEqual(got, _bits(case["matches"], len(paths)))

    def test_oracle_covers_the_review_syntax(self):
        patterns = {c["pattern"] for c in self.oracle["cases"]}
        for p in ("!rust/**", "!!rust/**", "/rust/**", "./rust/**", "rust/{a,b}/**", "rust/[ab].rs", "rust/@(a|b)/*.rs", "!(docs)/**", "(a|b", "{a,b"):
            self.assertIn(p, patterns)


@unittest.skipUnless(
    os.environ.get("PICOMATCH_2_3_DIR") and shutil.which("node"),
    "set PICOMATCH_2_3_DIR to a picomatch 2.3.x checkout for live differential fuzzing",
)
class PicomatchLiveDifferentialTest(unittest.TestCase):
    TOKENS = ["a", "b", ".", "/", "/", "*", "**", "?", "[ab]", "[^a]", "[a-c]", "[[:alpha:]]", "{a,b}", "{a..c}",
              "{", "}", ",", "(a|b)", "(", ")", "|", "@(a|b)", "+(a)", "*(a)", "?(a)", "!(a)", "!(*.rs)", "\\*", "!", "./", "+", "$", "rs"]
    SEGMENTS = ["a", "b", "ab", "a.rs", ".a", ".cargo", "a(b)", "[ab]", "{a,b}", "a*", "!a", "a+b", "1", "aa"]

    def test_random_patterns(self):
        rnd = random.Random(int(os.environ.get("PICOMATCH_FUZZ_SEED", "797")))
        patterns = sorted({"".join(rnd.choice(self.TOKENS) for _ in range(rnd.randint(1, 6))) for _ in range(1500)})
        paths = sorted({"/".join(rnd.choice(self.SEGMENTS) for _ in range(rnd.randint(1, 4))) for _ in range(200)})
        script = (
            "const pm=require(process.argv[1]);const v=require(process.argv[1]+'/package.json').version;"
            "if(!v.startsWith('2.3.'))throw new Error('picomatch 2.3.x required, got '+v);"
            "const i=JSON.parse(require('fs').readFileSync(0,'utf8'));"
            "process.stdout.write(JSON.stringify(i.patterns.map(p=>{const m=pm(p,{dot:true},true);"
            "return [m.state.negated?1:0,i.paths.map(x=>m(x)?'1':'0').join('')]})))"
        )
        out = subprocess.run(
            ["node", "-e", script, os.environ["PICOMATCH_2_3_DIR"]],
            input=json.dumps({"patterns": patterns, "paths": paths}),
            check=True, capture_output=True, text=True,
        ).stdout
        for pattern, (negated, expected) in zip(patterns, json.loads(out)):
            with self.subTest(pattern=pattern):
                m = pm.compile_glob(pattern)
                self.assertEqual((int(m.negated), "".join("1" if m(p) else "0" for p in paths)), (negated, expected))


class GlobTest(unittest.TestCase):
    CASES = [
        ("rust/**", "rust/cadpeek_rs/Cargo.toml", True),
        ("rust/**", "rust/.cargo/config.toml", True),  # dot: true
        ("rust/**", "rust", True),  # picomatch：x/** 也匹配 x 本身
        ("rust/**", "rustacean/x.rs", False),
        ("rust/**", "x/rust/a.rs", False),
        ("examples/**", "examples2/a.js", False),
        ("scripts/eval/agent_ab/compiler.d.ts", "scripts/eval/agent_ab/compiler.d.tsx", False),
        ("scripts/eval/agent_ab/compiler.d.ts", "scripts/eval/agent_ab/compilerXd.ts", False),
        ("scripts/*.py", "scripts/ci/a.py", False),
        ("a/**/b.txt", "a/b.txt", True),  # ** 匹配零段
        ("a/?.txt", "a/12.txt", False),
        # 复核点名的语法
        ("!rust/**", "rust/a.rs", False),
        ("!rust/**", "docs/a.md", True),
        ("!!rust/**", "rust/a.rs", True),  # 偶数个 ! 抵消
        ("rust/{a,b}/**", "rust/b/x.rs", True),
        ("rust/{a,b}/**", "rust/c/x.rs", False),
        ("rust/*.{rs,toml}", "rust/Cargo.toml", True),
        ("rust/[ab].rs", "rust/a.rs", True),
        ("rust/[ab].rs", "rust/[ab].rs", True),  # picomatch 同时按字面量匹配方括号
        ("rust/[^a].rs", "rust/a.rs", False),
        ("rust/@(a|b)/*.rs", "rust/a/x.rs", True),
        ("rust/(a|b)/*.rs", "rust/b/x.rs", True),
        ("rust/!(a)/*.rs", "rust/a/x.rs", False),
        ("rust/!(a)/*.rs", "rust/c/x.rs", True),
        ("rust/+(a)b", "rust/aab", True),
        ("/rust/**", "rust/a.rs", False),  # 开头的 / 只匹配绝对路径
        ("./rust/**", "rust/a.rs", True),  # ./ 前缀被剥掉
        ("rust/\\*.rs", "rust/*.rs", True),
        ("rust/\\*.rs", "rust/a.rs", False),
        ("{a,b", "a", False),  # 不配对：JS 正则非法，picomatch 永不匹配
        ("a]", "a]", True),
    ]

    def test_matching_table(self):
        for pattern, path, expected in self.CASES:
            with self.subTest(pattern=pattern, path=path):
                self.assertIs(pm.compile_glob(pattern)(path), expected)

    def test_negated_flag_follows_picomatch_state(self):
        self.assertTrue(pm.compile_glob("!a").negated)
        self.assertFalse(pm.compile_glob("!!a").negated)
        self.assertFalse(pm.compile_glob("!(a)").negated)  # 扩展 glob，不是整体取反

    def test_only_inputs_picomatch_rejects_fail(self):
        with self.assertRaises(pm.PicomatchError):
            pm.compile_glob("")
        with self.assertRaises(pm.PicomatchError):
            pm.compile_glob("a" * (pm.MAX_LENGTH + 1))
        with self.assertRaises(gate.FilterError):
            _filter("rust:\n  - ''\n")

    def test_js_regex_dialect_conversion(self):
        # JS 的 $ 不匹配末尾换行之前；. 不匹配 \r；未定义字母转义是恒等转义。
        self.assertFalse(pm.compile_glob("a")("a\n"))
        self.assertFalse(pm.compile_glob("a/**")("a/x\ry"))  # globstar 里的 . 不跨行终止符
        self.assertTrue(pm.compile_glob("a?b")("a\rb"))  # [^/] 本身可以匹配 \r
        self.assertTrue(pm.compile_glob("a\\qb")("aqb"))
        self.assertIsNone(pm.js_regex_to_python("(a"))
        self.assertIsNone(pm.js_regex_to_python("a++"))  # Python 3.11 的占有量词在 JS 中非法
        self.assertIsNone(pm.js_regex_to_python("[b-a]"))


# --------------------------------------------------------- filter semantics


class FilterSemanticsTest(unittest.TestCase):
    def test_some_every_and_excludes(self):
        y = "rust:\n  - 'rust/**'\n  - '!**/*.md'\n"
        some = _filter(y)
        self.assertTrue(some.covers("rust/a.md"))  # some：'!**/*.md' 不命中 md，但 rust/** 命中
        self.assertTrue(some.covers("docs/a.txt"))  # some：'!**/*.md' 命中一切非 md
        swe = _filter(y, "some-with-excludes")
        self.assertTrue(swe.covers("rust/a.rs"))
        self.assertFalse(swe.covers("rust/a.md"))  # 排除是终局
        self.assertFalse(swe.covers("docs/a.txt"))
        self.assertFalse(_filter("rust:\n  - '!a'\n", "some-with-excludes").covers("b"))  # 只有排除时永不匹配
        every = _filter(y, "every")
        self.assertTrue(every.covers("rust/a.rs"))
        self.assertFalse(every.covers("rust/a.md"))
        self.assertFalse(every.covers("docs/a.txt"))

    def test_status_keyed_rules(self):
        pf = _filter("rust:\n  - added|Modified: 'a/**'\n  - deleted:\n      - 'a/**'\n      - 'b'\n")
        self.assertEqual(pf.missing_statuses("a/x"), ("copied", "renamed", "unmerged"))
        self.assertEqual(pf.missing_statuses("b"), tuple(s for s in ALL if s != "deleted"))
        self.assertTrue(_filter("rust:\n  - added|copied|deleted|modified|renamed|unmerged: a\n").covers("a"))

    def test_anchors_aliases_and_nesting(self):
        filters = gate.build_filters(
            "shared: &shared\n  - 'examples/**'\n  - &fx 'tests/fixtures/**'\n"
            "rust:\n  - *shared\n  - - 'rust/**'\n  - {added: *fx}\n"
        )
        self.assertTrue(filters["rust"].covers("examples/a.json"))
        self.assertTrue(filters["rust"].covers("rust/a.rs"))
        self.assertTrue(filters["rust"].covers("tests/fixtures/x"))

    def test_invalid_configurations_fail_closed(self):
        for text, q in (
            ("rust:\n  - 'a'\n", "any"),
            ("rust:\n  - true\n", "some"),
            ("rust:\n  - added: 1\n", "some"),
            ("rust:\n  - *nope\n", "some"),
            ("rust:\n  - a\nrust:\n  - b\n", "some"),
            ("rust:\n  - |\n    a\n", "some"),
            ("", "some"),
        ):
            with self.subTest(text=text, q=q):
                with self.assertRaises(gate.FilterError):
                    gate.build_filters(text, q)


class FilterYamlTest(unittest.TestCase):
    # 期望值取自 js-yaml 4.1.0（paths-filter v4 的解析器）；("N",) 表示非字符串标量。
    CASES = [
        ("rust:\n- rust/**\n- a/b\n", {"rust": ["rust/**", "a/b"]}),
        ("rust: 'rust/**'\n", {"rust": "rust/**"}),
        ("rust: [a, 'b', \"c\",]\n", {"rust": ["a", "b", "c"]}),
        ("rust: [a, {added: b}, 'c,d', \"e]f\"]\n", {"rust": ["a", {"added": "b"}, "c,d", "e]f"]}),
        ("rust:\n  - a # comment\n  # full\n  - 'b # x'\n  - c#d\n", {"rust": ["a", "b # x", "c#d"]}),
        ("rust:\n  - 'it''s'\n  - \"t\\tx\"\n  - \"x\\u00e9\"\n", {"rust": ["it's", "t\tx", "x\u00e9"]}),
        ("rust:\n  - yes\n  - on\n  - c:/x\n  - -a\n", {"rust": ["yes", "on", "c:/x", "-a"]}),  # YAML 1.2：yes/on 是字符串
        ("rust:\n  - 1\n  - null\n  - ~\n  - 0x1F\n  - .inf\n  - 1_000\n", {"rust": [("N",)] * 6}),
        ("rust:\n  - a: b\n", {"rust": [{"a": "b"}]}),
        ("rust:\n  - added|modified:\n      - 'a'\n    deleted: c\n", {"rust": [{"added|modified": ["a"], "deleted": "c"}]}),
        ("rust:\n  - &x {added: a}\n  - *x\n", {"rust": [{"added": "a"}, {"added": "a"}]}),
        ("'quoted key':\n  - a\ntrue:\n  - b\n", {"quoted key": ["a"], "true": ["b"]}),
        ("- a\n- b\n", {"0": "a", "1": "b"}),  # 数组根：Object.entries 给出下标键
    ]

    @staticmethod
    def _norm(v):
        if isinstance(v, gate._NonString):
            return ("N",)
        if isinstance(v, list):
            return [FilterYamlTest._norm(x) for x in v]
        if isinstance(v, dict):
            return {k: FilterYamlTest._norm(x) for k, x in v.items()}
        return v

    def test_matches_js_yaml(self):
        for text, expected in self.CASES:
            with self.subTest(text=text):
                self.assertEqual(self._norm(gate.load_filter_yaml(text)), expected)


class WorkflowParseTest(unittest.TestCase):
    TEXT = (
        "jobs:\n  c:\n    steps:\n      - name: detect\n        uses: dorny/paths-filter@v4  # pin\n"
        "        id: f\n        with:\n          token: ''\n          predicate-quantifier: \"every\"\n"
        "          filters: |\n            rust:\n              - 'rust/**'\n\n              # comment\n"
        "              - \"rust/**/*.rs\"\n            web:\n              - web/**\n"
        "      - run: echo\n  next:\n    runs-on: x\n"
    )

    def test_parse_step(self):
        (step,) = gate.find_paths_filter_steps(self.TEXT)
        self.assertEqual(step.quantifier, "every")
        self.assertTrue(step.filters.startswith("rust:\n  - 'rust/**'\n"))
        filters = gate.parse_path_filters(self.TEXT)
        self.assertEqual(set(filters), {"rust", "web"})
        self.assertEqual(filters["rust"].quantifier, "every")
        self.assertTrue(filters["rust"].covers("rust/a.rs"))
        self.assertFalse(filters["rust"].covers("rust/Cargo.toml"))  # every

    def test_config_file_input(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            (repo / ".github").mkdir()
            (repo / ".github/filters.yml").write_text("rust:\n  - 'rust/**'\n", encoding="utf-8")
            text = "steps:\n  - uses: dorny/paths-filter@v4\n    with:\n      filters: .github/filters.yml\n"
            self.assertTrue(gate.load_path_filter(text, "rust", repo).covers("rust/x"))
            with self.assertRaises(gate.FilterError):
                gate.load_path_filter(text.replace("filters.yml", "missing.yml"), "rust", repo)

    def test_errors(self):
        with self.assertRaises(gate.FilterError):
            gate.parse_path_filters("jobs: {}\n")
        with self.assertRaises(gate.FilterError):
            gate.parse_path_filters(self.TEXT.replace("            web:\n", "            rust:\n"))
        with self.assertRaises(gate.FilterError):
            gate.parse_path_filters(self.TEXT.replace("- web/**", "web/** oops"))
        with self.assertRaises(gate.FilterError):
            gate.parse_path_filters(self.TEXT.replace("filters: |", "filters: >"))
        twice = self.TEXT + "  d:\n    steps:\n      - uses: dorny/paths-filter@v4\n        with:\n          filters: |\n            rust:\n              - a\n"
        with self.assertRaises(gate.FilterError):
            gate.load_path_filter(twice, "rust")


# ---------------------------------------------------------- input discovery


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
            '#[path = "../../plugins/mod.rs"]\nmod plugins;\nconst P: &[u8] = include_bytes!("../assets/p.pack");\n'
            # 不含 / 或不以 ../ 开头的 include 实参同样相对源文件目录，而不是仓库根
            'const S: &str = include_str!("stdlib.js");\nconst T: &[u8] = include_bytes! ( "tpl/t.html" );\n'
        ),
        "rust/a/src/stdlib.js": "",
        "rust/a/src/tpl/t.html": "",
        "rust/a/tpl/t.html": "",
        "rust/a/assets/p.pack": "",
        "rust/a/assets/unused.txt": "",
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
        self.internal = {i.path for i in self.report.internal_inputs}

    def test_resolution_rules(self):
        self.assertEqual(self.inputs, self.EXTERNAL)
        self.assertNotIn("docs/other.md", self.inputs)

    def test_internal_inputs(self):
        self.assertEqual(
            self.internal,
            {
                "rust/a/Cargo.toml",
                "rust/crates/b/Cargo.toml",
                "rust/a/src/lib.rs",
                "rust/a/tests/t.rs",
                "rust/plugins/mod.rs",
                "rust/a/assets/p.pack",  # include_bytes! 引用的 rust/ 内资源
                "rust/a/src/stdlib.js",  # include_str!("stdlib.js")
                "rust/a/src/tpl/t.html",  # include_bytes!("tpl/t.html")
            },
        )
        self.assertNotIn("rust/a/assets/unused.txt", self.internal)
        self.assertNotIn("rust/a/tpl/t.html", self.internal)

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
            head = "steps:\n  - uses: dorny/paths-filter@v4\n    with:\n"
            base = head + "      filters: |\n        rust:\n          - 'rust/**'\n"
            wf.write_text(base, encoding="utf-8")
            files = list(self.FILES)
            report = gate.verify(repo, ".github/workflows/ci.yml", "rust", files)
            self.assertEqual({u.path for u in report.uncovered}, self.EXTERNAL)
            extra = "".join(
                f"          - '{g}'\n"
                for g in ("docs/guide.md", "{data,fmt}/**", "tests/data/**", "tools/**", "vendor/**", ".cargo/**")
            )
            wf.write_text(base + extra, encoding="utf-8")
            self.assertEqual(gate.verify(repo, ".github/workflows/ci.yml", "rust", files).uncovered, [])
            # 排除 rust/ 内被 include_bytes! 的资源：内部输入同样要报出来。
            wf.write_text(
                head + "      predicate-quantifier: some-with-excludes\n      filters: |\n        rust:\n"
                "          - 'rust/**'\n          - '!**/*.pack'\n" + extra,
                encoding="utf-8",
            )
            self.assertEqual(
                {u.path for u in gate.verify(repo, ".github/workflows/ci.yml", "rust", files).uncovered},
                {"rust/a/assets/p.pack"},
            )
            wf.write_text(head + "      filters: |\n        rust:\n          - 'examples/**'\n", encoding="utf-8")
            report = gate.verify(repo, ".github/workflows/ci.yml", "rust", files)
            self.assertEqual({u.path for u in report.uncovered}, self.EXTERNAL | self.internal)


if __name__ == "__main__":
    unittest.main()
