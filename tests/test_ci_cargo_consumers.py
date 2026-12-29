"""CI 中“现场调用 cargo 的 Python 测试”与 Rust 工具链/缓存的一致性守护（PR #961）。

``tests/test_layer_contracts.py::test_upstream_dwg`` 会在 pytest 里现场执行
``cargo test --no-default-features --features cli --test raw_reference``。凡是会跑到这类测试的
CI 作业，都必须在运行测试之前：

* 钉死与 ``rust-tests`` 作业相同版本的 ``dtolnay/rust-toolchain``（否则会悄悄落到 runner
  自带的浮动 stable 工具链上）；
* 用 ``Swatinem/rust-cache`` 只读（``save-if: false``）复用 ``rust-tests`` 的同特性集热缓存
  （``shared-key`` 一致）；否则冷编译会把 ``verify_layers.py`` 的 independent 层拖过单层截止
  时间，以 ``independent failed {'passed': 0, ...}`` 的形式整层失败。

不跑工具链的作业则必须显式排除这些测试（``-k "not <name>"`` 或 ``--ignore``）。

“哪些测试调用 cargo”与“independent 等层包含哪些用例”都从源码静态推导（AST），不手写名单；
只依赖标准库，可用 ``python3 -m unittest tests/test_ci_cargo_consumers.py`` 直接运行。
"""

from __future__ import annotations

import ast
import re
import unittest
from pathlib import Path
from typing import NamedTuple

REPO = Path(__file__).resolve().parents[1]
CI = REPO / ".github" / "workflows" / "ci.yml"
VERIFY_LAYERS = REPO / "scripts" / "eval" / "verify_layers.py"
REFERENCE_JOB = "rust-tests"
SCAN_DIRS = ("tests", "scripts/eval")


class Consumer(NamedTuple):
    file: str  # 相对仓库根目录的 posix 路径
    func: str


# --------------------------------------------------------------------------- 源码推导


def _argv_starts_with_cargo(node: ast.AST) -> bool:
    return (
        isinstance(node, (ast.List, ast.Tuple))
        and bool(node.elts)
        and isinstance(node.elts[0], ast.Constant)
        and node.elts[0].value == "cargo"
    )


def cargo_consumers_in_source(source: str, rel: str) -> set[Consumer]:
    """找出以 ``["cargo", ...]`` / ``("cargo", ...)`` 形式现场起 cargo 进程的 ``test_*`` 函数。

    只认 argv 序列首元素恰为 ``"cargo"``：报错信息里提到 cargo 的字符串不算调用。
    """
    found: set[Consumer] = set()
    for node in ast.walk(ast.parse(source)):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name.startswith("test"):
            if any(_argv_starts_with_cargo(inner) for inner in ast.walk(node)):
                found.add(Consumer(rel, node.name))
    return found


def cargo_consumers(repo: Path = REPO) -> set[Consumer]:
    found: set[Consumer] = set()
    for sub in SCAN_DIRS:
        for path in sorted((repo / sub).glob("*.py")):
            rel = path.relative_to(repo).as_posix()
            found |= cargo_consumers_in_source(path.read_text(encoding="utf-8"), rel)
    return found


def verify_layer_suites(source: str) -> dict[str, list[str]]:
    for node in ast.parse(source).body:
        if isinstance(node, ast.Assign) and any(
            isinstance(t, ast.Name) and t.id == "SUITES" for t in node.targets
        ):
            return ast.literal_eval(node.value)
    raise AssertionError("verify_layers.py 中找不到 SUITES")


# --------------------------------------------------------------------------- 工作流解析


def _jobs(text: str) -> dict[str, list[str]]:
    jobs: dict[str, list[str]] = {}
    current = None
    in_jobs = False
    for line in text.splitlines():
        if line.startswith("jobs:"):
            in_jobs = True
            continue
        if in_jobs and re.match(r"^[A-Za-z]", line):
            in_jobs = False
        m = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", line) if in_jobs else None
        if m:
            current = m.group(1)
            jobs[current] = []
        elif current is not None and in_jobs:
            jobs[current].append(line)
    return jobs


def _steps(job_lines: list[str]) -> list[str]:
    steps: list[list[str]] = []
    for line in job_lines:
        if re.match(r"^      - ", line):
            steps.append([line])
        elif steps and not re.match(r"^      #", line):
            steps[-1].append(line)
    return ["\n".join(s) for s in steps]


def _toolchain(step: str) -> str | None:
    m = re.search(r"uses:\s*dtolnay/rust-toolchain@(\S+)", step)
    return m.group(1) if m else None


def _with(step: str, key: str) -> str | None:
    m = re.search(rf"^\s+{re.escape(key)}:\s*(.+?)\s*$", step, re.M)
    return m.group(1) if m else None


def _is_rust_cache(step: str) -> bool:
    return re.search(r"uses:\s*Swatinem/rust-cache@", step) is not None


def _reached_by_verify_layers(step: str, consumers: set[Consumer], suites: dict[str, list[str]]) -> set[Consumer]:
    layers = re.findall(r"--layer[= ](\w+)", step) or list(suites)
    selectors = {sel for layer in layers for sel in suites.get(layer, [])}
    return {c for c in consumers if c.file in selectors or f"{c.file}::{c.func}" in selectors}


def _reached_by_pytest(step: str, consumers: set[Consumer]) -> set[Consumer]:
    reached = set()
    for c in consumers:
        deselected = re.search(rf"-k\s+[\"'][^\"']*\bnot\s+{re.escape(c.func)}\b", step) is not None
        ignored = c.file in step and re.search(r"--ignore[= ]", step) is not None
        collected = c.file in step or re.search(r"\s(\./)?tests/?(\s|\"|'|$)", step) is not None
        if collected and not deselected and not ignored:
            reached.add(c)
    return reached


def violations(workflow_text: str, consumers: set[Consumer], suites: dict[str, list[str]]) -> list[str]:
    jobs = _jobs(workflow_text)
    ref_steps = _steps(jobs[REFERENCE_JOB])
    ref_toolchain = next(t for t in map(_toolchain, ref_steps) if t)
    ref_key = next(_with(s, "shared-key") for s in ref_steps if _is_rust_cache(s))
    problems: list[str] = []
    for job, lines in jobs.items():
        steps = _steps(lines)
        reached: set[Consumer] = set()
        first_run = None
        for i, step in enumerate(steps):
            hit: set[Consumer] = set()
            if "scripts/eval/verify_layers.py" in step:
                hit = _reached_by_verify_layers(step, consumers, suites)
            elif re.search(r"(\bpytest\b\s)|(-m\s+pytest\b)", step) and "run:" in step:
                hit = _reached_by_pytest(step, consumers)
            if hit and first_run is None:
                first_run = i
            reached |= hit
        if not reached:
            continue
        names = ", ".join(sorted(f"{c.file}::{c.func}" for c in reached))
        tc = [(i, _toolchain(s)) for i, s in enumerate(steps) if _toolchain(s)]
        cache = [(i, s) for i, s in enumerate(steps) if _is_rust_cache(s)]
        if not tc or tc[0][0] > first_run:
            problems.append(f"{job}: 运行 {names} 前缺少 dtolnay/rust-toolchain")
        elif tc[0][1] != ref_toolchain:
            problems.append(f"{job}: 工具链 {tc[0][1]} 与 {REFERENCE_JOB} 的 {ref_toolchain} 不一致")
        if not cache or cache[0][0] > first_run:
            problems.append(f"{job}: 运行 {names} 前缺少 Swatinem/rust-cache")
            continue
        step = cache[0][1]
        if _with(step, "workspaces") != "rust/cadpeek_rs":
            problems.append(f"{job}: rust-cache 的 workspaces 必须是 rust/cadpeek_rs")
        if _with(step, "shared-key") != ref_key:
            problems.append(f"{job}: rust-cache shared-key 必须复用 {REFERENCE_JOB} 的 {ref_key}")
        if _with(step, "save-if") != "false":
            problems.append(f"{job}: rust-cache 只读复用，save-if 必须为 false")
    return problems


# --------------------------------------------------------------------------- 测试


class CargoConsumerDiscoveryTests(unittest.TestCase):
    def test_repository_consumers_are_derived_not_listed(self) -> None:
        found = cargo_consumers()
        self.assertIn(Consumer("tests/test_layer_contracts.py", "test_upstream_dwg"), found)
        # 只在报错提示里出现 `cargo build` 的字符串不是调用。
        self.assertFalse(any(c.file == "tests/test_build_consistency.py" for c in found))

    def test_argv_forms(self) -> None:
        src = (
            "import subprocess\n"
            "def test_list():\n    subprocess.run(['cargo', 'test'])\n"
            "def test_tuple():\n    subprocess.run(('cargo', 'build'))\n"
            "def test_nested():\n    def inner():\n        return ['cargo']\n    inner()\n"
            "def test_message_only():\n    raise AssertionError('rebuild with cargo build')\n"
            "def test_not_first():\n    subprocess.run(['echo', 'cargo'])\n"
            "def test_empty():\n    subprocess.run([])\n"
            "def helper():\n    subprocess.run(['cargo', 'x'])\n"
        )
        self.assertEqual(
            {c.func for c in cargo_consumers_in_source(src, "t.py")},
            {"test_list", "test_tuple", "test_nested"},
        )

    def test_verify_layers_independent_reaches_upstream_dwg(self) -> None:
        suites = verify_layer_suites(VERIFY_LAYERS.read_text(encoding="utf-8"))
        self.assertIn("tests/test_layer_contracts.py::test_upstream_dwg", suites["independent"])


class CargoConsumerWorkflowTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.text = CI.read_text(encoding="utf-8")
        cls.consumers = cargo_consumers()
        cls.suites = verify_layer_suites(VERIFY_LAYERS.read_text(encoding="utf-8"))

    def _check(self, text: str) -> list[str]:
        return violations(text, self.consumers, self.suites)

    def _mutate(self, old: str, new: str) -> str:
        self.assertEqual(self.text.count(old), 1, old)
        return self.text.replace(old, new)

    def _verify_job_block(self) -> str:
        start = self.text.index("  python-verify-layers:\n")
        end = self.text.index("\n  python-eval-gates:\n")
        return self.text[start:end]

    def _mutate_verify(self, old: str, new: str) -> str:
        block = self._verify_job_block()
        self.assertEqual(block.count(old), 1, old)
        return self.text.replace(block, block.replace(old, new))

    def test_current_workflow_is_consistent(self) -> None:
        self.assertEqual(self._check(self.text), [])

    def test_verify_layers_job_is_the_only_cargo_consumer_job(self) -> None:
        # 去掉其工具链与缓存后，恰好只有 python-verify-layers 报错：串行/并行 pytest 作业已显式排除。
        block = self._verify_job_block()
        stripped = re.sub(r"      - uses: dtolnay/rust-toolchain@\S+\n", "", block)
        stripped = re.sub(r"      - uses: Swatinem/rust-cache@v2\n(        .*\n|          .*\n)+", "", stripped)
        problems = self._check(self.text.replace(block, stripped))
        self.assertTrue(problems)
        self.assertTrue(all(p.startswith("python-verify-layers:") for p in problems), problems)

    def test_missing_toolchain_is_rejected(self) -> None:
        text = self._mutate_verify("      - uses: dtolnay/rust-toolchain@1.98.0\n", "")
        self.assertTrue(any("缺少 dtolnay/rust-toolchain" in p for p in self._check(text)))

    def test_floating_or_mismatched_toolchain_is_rejected(self) -> None:
        for version in ("stable", "1.97.0"):
            with self.subTest(version=version):
                text = self._mutate_verify("rust-toolchain@1.98.0", f"rust-toolchain@{version}")
                self.assertTrue(any("不一致" in p for p in self._check(text)))

    def test_missing_cache_is_rejected(self) -> None:
        text = self._mutate_verify(
            "      - uses: Swatinem/rust-cache@v2\n        with:\n          workspaces: rust/cadpeek_rs\n"
            "          shared-key: rust-tests-linux\n          save-if: false\n",
            "",
        )
        self.assertTrue(any("缺少 Swatinem/rust-cache" in p for p in self._check(text)))

    def test_cold_cache_key_is_rejected(self) -> None:
        text = self._mutate_verify("shared-key: rust-tests-linux", "shared-key: python-verify-linux")
        self.assertTrue(any("shared-key" in p for p in self._check(text)))

    def test_cache_writes_from_verify_job_are_rejected(self) -> None:
        for value in ("true", "${{ github.ref == 'refs/heads/main' }}"):
            with self.subTest(value=value):
                text = self._mutate_verify("save-if: false", f"save-if: {value}")
                self.assertTrue(any("save-if" in p for p in self._check(text)))

    def test_wrong_workspace_is_rejected(self) -> None:
        text = self._mutate_verify("workspaces: rust/cadpeek_rs", "workspaces: rust")
        self.assertTrue(any("workspaces" in p for p in self._check(text)))

    def test_toolchain_after_tests_is_rejected(self) -> None:
        block = self._verify_job_block()
        moved = block.replace("      - uses: dtolnay/rust-toolchain@1.98.0\n", "", 1)
        moved = moved.replace(
            "      - name: Upload verification results\n",
            "      - uses: dtolnay/rust-toolchain@1.98.0\n      - name: Upload verification results\n",
        )
        problems = self._check(self.text.replace(block, moved))
        self.assertTrue(any("缺少 dtolnay/rust-toolchain" in p for p in problems), problems)

    def test_serial_job_must_keep_deselecting_cargo_tests(self) -> None:
        text = self._mutate('-k "not test_upstream_dwg" ', "")
        problems = self._check(text)
        self.assertTrue(any(p.startswith("python-pytest-serial:") for p in problems), problems)

    def test_parallel_job_must_keep_ignoring_cargo_test_files(self) -> None:
        text = self._mutate('IGNORE_ARGS+=(--ignore="$t")', "IGNORE_ARGS+=()")
        problems = self._check(text)
        self.assertTrue(any(p.startswith("python-pytest-parallel:") for p in problems), problems)

    def test_layer_selection_without_cargo_needs_no_toolchain(self) -> None:
        block = self._verify_job_block()
        stripped = re.sub(r"      - uses: dtolnay/rust-toolchain@\S+\n", "", block)
        stripped = re.sub(r"      - uses: Swatinem/rust-cache@v2\n(        .*\n|          .*\n)+", "", stripped)
        stripped = stripped.replace(
            "verify_layers.py --out verification", "verify_layers.py --layer runtime --layer contract --out verification"
        )
        self.assertEqual(self._check(self.text.replace(block, stripped)), [])
        independent = stripped.replace("--layer contract", "--layer independent")
        self.assertTrue(self._check(self.text.replace(block, independent)))

    def test_no_consumers_means_no_requirements(self) -> None:
        block = self._verify_job_block()
        stripped = re.sub(r"      - uses: dtolnay/rust-toolchain@\S+\n", "", block)
        self.assertEqual(violations(self.text.replace(block, stripped), set(), self.suites), [])


if __name__ == "__main__":
    unittest.main()
